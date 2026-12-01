//! Player RTSP com FFmpeg: uma thread por stream, baixa latência, reconexão
//! com espera crescente e entrega do quadro mais recente em RGBA.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use ffmpeg_next as ff;
use rtsp_viewer_core::application::ports::{
    DecodeMode, PlaybackHandle, PlayerEvent, PlayerSink, PlayerState, StreamError, StreamInfo,
    StreamPlayer, StreamRequest, Transport, VideoFrame,
};
use rtsp_viewer_core::domain::{ReconnectPolicy, redact_credentials};

use crate::hw::{self, HwDevice};
use crate::open;

#[derive(Debug, Clone)]
pub struct PlayerConfig {
    /// Tenta decodificar por hardware antes do software.
    pub hardware_decoding: bool,
    /// Timeout de socket (conexão e leitura).
    pub socket_timeout: Duration,
    /// Falha de hardware simulada, só para testes.
    #[cfg(test)]
    fault: Option<HwFault>,
    /// Transportes tentados, em ordem, só para testes.
    #[cfg(test)]
    attempts: Option<Arc<Mutex<Vec<Transport>>>>,
}

impl Default for PlayerConfig {
    fn default() -> Self {
        Self {
            hardware_decoding: true,
            socket_timeout: Duration::from_secs(5),
            #[cfg(test)]
            fault: None,
            #[cfg(test)]
            attempts: None,
        }
    }
}

/// Pontos do caminho de hardware em que os testes simulam falha.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum HwFault {
    /// Abertura do decodificador com o dispositivo ligado.
    Open,
    /// Cópia do quadro da GPU para a memória.
    Transfer,
}

/// Indica se os testes pediram a falha `which`; fora dos testes, nunca.
fn injected(config: &PlayerConfig, which: HwFault) -> bool {
    #[cfg(test)]
    {
        config.fault == Some(which)
    }
    #[cfg(not(test))]
    {
        let _ = (config, which);
        false
    }
}

/// Falhas seguidas de cópia da GPU que fazem a câmera passar para software.
const MAX_TRANSFER_FAILURES: u32 = 10;
/// Tempo máximo, desde o primeiro quadro-chave aceito pelo decodificador,
/// para o hardware entregar o primeiro quadro antes de passar para software.
/// Conta a partir do quadro-chave, e não do primeiro pacote, porque antes
/// dele nenhum decodificador entrega quadro: câmeras com GOP longo ("smart
/// codec") não podem ser confundidas com falha de hardware.
const HW_FIRST_FRAME_TIMEOUT: Duration = Duration::from_secs(8);

/// Decide quando o caminho de hardware de uma sessão falhou. Não depende de
/// FFmpeg nem do relógio: o laço da sessão informa os eventos e o instante.
#[derive(Debug, Default)]
struct HwWatchdog {
    /// Primeiro quadro-chave aceito pelo decodificador.
    keyframe_at: Option<Instant>,
    /// Algum quadro já foi entregue.
    frame_seen: bool,
    /// Cópias da GPU que falharam em sequência.
    transfer_failures: u32,
}

impl HwWatchdog {
    /// O decodificador aceitou um pacote de quadro-chave.
    fn on_keyframe_sent(&mut self, now: Instant) {
        self.keyframe_at.get_or_insert(now);
    }

    /// Um quadro decodificado foi entregue.
    fn on_frame(&mut self) {
        self.frame_seen = true;
    }

    fn on_transfer_ok(&mut self) {
        self.transfer_failures = 0;
    }

    fn on_transfer_failed(&mut self) {
        self.transfer_failures += 1;
    }

    /// Verdadeiro quando a sessão deve ser reaberta por software.
    fn should_fall_back(&self, now: Instant) -> bool {
        if self.transfer_failures >= MAX_TRANSFER_FAILURES {
            return true;
        }
        !self.frame_seen
            && self
                .keyframe_at
                .is_some_and(|t| now.saturating_duration_since(t) > HW_FIRST_FRAME_TIMEOUT)
    }
}

/// Prazo para o primeiro pacote de vídeo depois do `PLAY`. Sem pacote nesse
/// prazo, a tentativa conta como falha de transporte (design D3).
const NO_PACKET_TIMEOUT: Duration = Duration::from_secs(5);

/// Fase de uma tentativa de conexão, que decide a reserva UDP.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Phase {
    /// Conexão, `DESCRIBE` e `SETUP`: o `PLAY` ainda não foi pedido.
    Setup,
    /// Depois do `PLAY`, antes do primeiro pacote de vídeo.
    AwaitingVideo,
    /// Algum pacote de vídeo já chegou.
    Streaming,
}

/// Por que uma tentativa falhou, antes de virar erro do domínio.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Failure {
    /// Erro devolvido pelo FFmpeg.
    Ffmpeg(ff::Error),
    /// Nenhum pacote de vídeo em `NO_PACKET_TIMEOUT` depois do `PLAY`.
    NoPackets,
    /// Falha já traduzida, que não depende do transporte: sem vídeo, codec
    /// não suportado.
    Stream(StreamError),
}

impl Failure {
    fn into_error(self) -> StreamError {
        match self {
            Failure::Ffmpeg(ff::Error::Eof) => {
                StreamError::Unreachable("a câmera encerrou o stream".into())
            }
            Failure::Ffmpeg(e) => classify(&e),
            Failure::NoPackets => StreamError::Unreachable(format!(
                "nenhum pacote de vídeo em {} s",
                NO_PACKET_TIMEOUT.as_secs()
            )),
            Failure::Stream(e) => e,
        }
    }
}

/// Erros de sistema que, na fase de `SETUP`, indicam transporte recusado:
/// `EPROTONOSUPPORT` (o FFmpeg devolve quando a câmera responde 461
/// "Unsupported Transport") e `ECONNRESET` (conexão derrubada pela câmera).
/// No Windows, a rede também pode devolver os códigos do Winsock.
#[cfg(windows)]
const TRANSPORT_ERRNOS: [i32; 4] = [
    ff::ffi::EPROTONOSUPPORT,
    ff::ffi::ECONNRESET,
    10043, // WSAEPROTONOSUPPORT
    10054, // WSAECONNRESET
];
#[cfg(not(windows))]
const TRANSPORT_ERRNOS: [i32; 2] = [ff::ffi::EPROTONOSUPPORT, ff::ffi::ECONNRESET];

/// Decide se uma tentativa que falhou deve ser repetida, uma vez e sem
/// espera, pelo outro transporte (design D3). A spec chama a decisão de
/// `should_try_udp`; ela vale também para voltar ao TCP quando o transporte
/// lembrado era UDP.
///
/// - Só falhas antes do primeiro pacote de vídeo contam.
/// - No `SETUP`: status RTSP que não seja 401, 403 ou 404, como 461, ou a
///   conexão fechada pela câmera. Falha de conexão TCP (porta fechada, câmera
///   desligada) não: o RTSP usa TCP nos dois transportes, e o UDP não ajudaria.
///   A fase inclui o `DESCRIBE`: um 4xx/5xx nele também troca, uma tentativa
///   inútil e limitada a uma por abertura (imprecisão aceita, ADR 0002).
/// - Depois do `PLAY`: nenhum pacote em 5 s ou a conexão perdida, exceto
///   autenticação, caminho inexistente, sem vídeo e codec não suportado.
fn should_switch_transport(phase: Phase, failure: &Failure) -> bool {
    use ff::Error as E;
    match (phase, failure) {
        (Phase::Streaming, _) | (_, Failure::Stream(_)) => false,
        (Phase::Setup, Failure::NoPackets) => false,
        (Phase::AwaitingVideo, Failure::NoPackets) => true,
        (Phase::Setup, Failure::Ffmpeg(e)) => match e {
            E::HttpBadRequest | E::HttpOther4xx | E::HttpServerError | E::InvalidData => true,
            E::Eof => true,
            E::Other { errno } => TRANSPORT_ERRNOS.contains(errno),
            _ => false,
        },
        (Phase::AwaitingVideo, Failure::Ffmpeg(e)) => !matches!(
            e,
            E::Exit
                | E::HttpUnauthorized
                | E::HttpForbidden
                | E::HttpNotFound
                | E::StreamNotFound
                | E::DecoderNotFound
        ),
    }
}

fn other(transport: Transport) -> Transport {
    match transport {
        Transport::Tcp => Transport::Udp,
        Transport::Udp => Transport::Tcp,
    }
}

/// Prazo do primeiro pacote de vídeo, consultado pelo callback de interrupção
/// do FFmpeg. Guarda milissegundos desde `base`; `u64::MAX` é sem prazo.
/// Cumprido (pacote de vídeo recebido), o prazo deixa de valer.
struct Deadline {
    base: Instant,
    at_ms: AtomicU64,
    met: AtomicBool,
}

impl Deadline {
    fn new() -> Self {
        Self {
            base: Instant::now(),
            at_ms: AtomicU64::new(u64::MAX),
            met: AtomicBool::new(false),
        }
    }

    fn elapsed_ms(&self) -> u64 {
        u64::try_from(self.base.elapsed().as_millis()).unwrap_or(u64::MAX - 1)
    }

    fn start(&self, after: Duration) {
        let after = u64::try_from(after.as_millis()).unwrap_or(u64::MAX / 2);
        self.at_ms
            .store(self.elapsed_ms().saturating_add(after), Ordering::SeqCst);
    }

    fn running(&self) -> bool {
        self.at_ms.load(Ordering::SeqCst) != u64::MAX
    }

    /// Um pacote de vídeo chegou: cancela o prazo.
    fn meet(&self) {
        self.met.store(true, Ordering::SeqCst);
        self.at_ms.store(u64::MAX, Ordering::SeqCst);
    }

    fn met(&self) -> bool {
        self.met.load(Ordering::SeqCst)
    }

    fn expired(&self) -> bool {
        let at = self.at_ms.load(Ordering::SeqCst);
        at != u64::MAX && self.elapsed_ms() >= at
    }
}

/// Transporte que deu o primeiro quadro, por câmera, chaveado pela URL sem
/// credenciais. Vive só na memória do processo: nada vai para disco.
#[derive(Debug, Clone, Default)]
struct TransportMemory(Arc<Mutex<HashMap<String, Transport>>>);

impl TransportMemory {
    fn get(&self, key: &str) -> Option<Transport> {
        self.0.lock().ok()?.get(key).copied()
    }

    fn remember(&self, key: &str, transport: Transport) {
        if let Ok(mut map) = self.0.lock() {
            map.insert(key.to_string(), transport);
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct FfmpegPlayer {
    config: PlayerConfig,
    /// Compartilhada entre os clones: o app abre cada câmera pelo mesmo player.
    transports: TransportMemory,
}

impl FfmpegPlayer {
    pub fn new(config: PlayerConfig) -> Self {
        Self {
            config,
            transports: TransportMemory::default(),
        }
    }
}

impl StreamPlayer for FfmpegPlayer {
    fn start(&self, request: StreamRequest, sink: PlayerSink) -> Box<dyn PlaybackHandle> {
        let stop = Arc::new(AtomicBool::new(false));
        let thread_stop = stop.clone();
        let config = self.config.clone();
        let transports = self.transports.clone();
        let sink = Arc::new(sink);
        let thread_sink = sink.clone();
        let spawned = thread::Builder::new()
            .name(format!("player-{}", request.camera_id))
            .spawn(move || run(&request, &thread_sink, &thread_stop, &config, &transports));
        if let Err(e) = spawned {
            sink(PlayerEvent::State(PlayerState::Failed(StreamError::Other(
                format!("não foi possível iniciar a reprodução: {e}"),
            ))));
        }
        Box::new(Handle { stop })
    }

    /// Cria o dispositivo de hardware numa thread, uma vez por processo, para
    /// que a primeira câmera não pague esse custo (design.md, D3). Não roda no
    /// boot: o dispositivo ocupa memória que o usuário só deve pagar quando
    /// mostra intenção de abrir uma câmera.
    fn prepare(&self) {
        static STARTED: AtomicBool = AtomicBool::new(false);
        if !self.config.hardware_decoding || STARTED.swap(true, Ordering::SeqCst) {
            return;
        }
        let _ = thread::Builder::new().name("hw-warm-up".into()).spawn(|| {
            if crate::init().is_ok() {
                hw::warm_up();
            }
        });
    }
}

struct Handle {
    stop: Arc<AtomicBool>,
}

impl PlaybackHandle for Handle {
    /// Sinaliza a parada sem bloquear: a thread sai na próxima checagem ou
    /// quando o FFmpeg consultar o callback de interrupção.
    fn stop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
    }
}

impl Drop for Handle {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
    }
}

/// Como uma sessão de conexão terminou.
enum SessionEnd {
    Stopped,
    /// Fim do stream ou erro, com a fase em que aconteceu e o tempo de
    /// reprodução efetiva.
    Lost {
        phase: Phase,
        failure: Failure,
        played_for: Duration,
    },
    /// O caminho de hardware falhou; a sessão deve ser reaberta por software.
    HardwareFailed,
}

fn run(
    request: &StreamRequest,
    sink: &PlayerSink,
    stop: &Arc<AtomicBool>,
    config: &PlayerConfig,
    transports: &TransportMemory,
) {
    if let Err(e) = crate::init() {
        sink(PlayerEvent::State(PlayerState::Failed(StreamError::Other(
            format!("FFmpeg não inicializou: {e}"),
        ))));
        return;
    }
    let mut policy = ReconnectPolicy::new();
    // Decidido por câmera: depois de uma falha de hardware, o resto da
    // reprodução desta câmera usa software.
    let mut hardware = config.hardware_decoding;
    // Transporte que já entregou vídeo nesta reprodução: a reabertura por
    // software, depois de falha de hardware, continua nele.
    let mut keep: Option<Transport> = None;
    sink(PlayerEvent::State(PlayerState::Connecting));
    loop {
        let first = keep
            .take()
            .or_else(|| transports.get(&request.display_url))
            .unwrap_or(Transport::Tcp);
        let (end, used) = connect(request, sink, stop, config, transports, hardware, first);
        match end {
            SessionEnd::Stopped => break,
            SessionEnd::HardwareFailed => {
                if stop.load(Ordering::SeqCst) {
                    break;
                }
                // Reabre na hora: não é falha de rede e só acontece uma vez.
                hardware = false;
                keep = Some(used);
            }
            SessionEnd::Lost {
                failure,
                played_for,
                ..
            } => {
                if stop.load(Ordering::SeqCst) {
                    break;
                }
                let error = failure.into_error();
                if !error.is_retryable() {
                    sink(PlayerEvent::State(PlayerState::Failed(error)));
                    return;
                }
                policy.record_playback(played_for);
                let (attempt, delay) = policy.next_delay();
                sink(PlayerEvent::State(PlayerState::Reconnecting {
                    attempt,
                    delay,
                }));
                if !sleep_unless_stopped(delay, stop) {
                    break;
                }
            }
        }
    }
    sink(PlayerEvent::State(PlayerState::Stopped));
}

/// Dorme em fatias curtas; devolve `false` se a parada foi pedida.
fn sleep_unless_stopped(total: Duration, stop: &AtomicBool) -> bool {
    let deadline = Instant::now() + total;
    while Instant::now() < deadline {
        if stop.load(Ordering::SeqCst) {
            return false;
        }
        thread::sleep(Duration::from_millis(50));
    }
    !stop.load(Ordering::SeqCst)
}

fn open_options(config: &PlayerConfig, transport: Transport) -> ff::Dictionary<'static> {
    let mut opts = ff::Dictionary::new();
    // `DESCRIBE` e `SETUP` na abertura; o `PLAY` é pedido depois (`open`).
    opts.set("initial_pause", "1");
    opts.set("fflags", "nobuffer");
    opts.set("flags", "low_delay");
    opts.set("probesize", "262144");
    opts.set("analyzeduration", "300000");
    opts.set("timeout", &config.socket_timeout.as_micros().to_string());
    match transport {
        Transport::Tcp => opts.set("rtsp_transport", "tcp"),
        Transport::Udp => {
            opts.set("rtsp_transport", "udp");
            // Fila de reordenação curta e espera de 100 ms por pacote fora de
            // ordem: perda vira artefato, não atraso acumulado.
            opts.set("reorder_queue_size", "128");
            opts.set("max_delay", "100000");
            // Buffer do socket para as rajadas de um quadro-chave 1080p.
            opts.set("buffer_size", "2097152");
        }
    }
    opts
}

/// Uma abertura: o transporte `first` e, se ele falhar por transporte antes
/// do primeiro pacote de vídeo, o outro, uma vez e sem espera (design D3).
/// Devolve como terminou e o transporte da última tentativa.
fn connect(
    request: &StreamRequest,
    sink: &PlayerSink,
    stop: &Arc<AtomicBool>,
    config: &PlayerConfig,
    transports: &TransportMemory,
    hardware: bool,
    first: Transport,
) -> (SessionEnd, Transport) {
    match session(request, sink, stop, config, transports, hardware, first) {
        SessionEnd::Lost {
            phase, ref failure, ..
        } if should_switch_transport(phase, failure) && !stop.load(Ordering::SeqCst) => {
            let second = other(first);
            let end = session(request, sink, stop, config, transports, hardware, second);
            (end, second)
        }
        end => (end, first),
    }
}

fn session(
    request: &StreamRequest,
    sink: &PlayerSink,
    stop: &Arc<AtomicBool>,
    config: &PlayerConfig,
    transports: &TransportMemory,
    hardware: bool,
    transport: Transport,
) -> SessionEnd {
    #[cfg(test)]
    if let Some(log) = &config.attempts {
        log.lock().unwrap().push(transport);
    }
    let lost = |phase, failure| SessionEnd::Lost {
        phase,
        failure,
        played_for: Duration::ZERO,
    };
    let deadline = Arc::new(Deadline::new());
    let interrupt_stop = stop.clone();
    let interrupt_deadline = deadline.clone();
    let opened = open::open_paused(
        request.url.expose(),
        // Pacote de vídeo recebido, mesmo durante a análise dos streams,
        // cumpre o prazo antes de ele ser conferido: câmera lenta não é
        // câmera sem pacotes.
        move |watch: &open::Watch| {
            if interrupt_deadline.running() && watch.video_packets_arrived() {
                interrupt_deadline.meet();
            }
            interrupt_stop.load(Ordering::SeqCst) || interrupt_deadline.expired()
        },
        open_options(config, transport),
    );
    let mut input = match opened {
        Ok(i) => i,
        Err(_) if stop.load(Ordering::SeqCst) => return SessionEnd::Stopped,
        Err(e) => return lost(Phase::Setup, Failure::Ffmpeg(e)),
    };

    // O prazo do primeiro pacote começa com o `PLAY`. Esgotado sem pacote de
    // vídeo, o callback de interrupção faz o FFmpeg desistir da leitura em
    // andamento.
    deadline.start(NO_PACKET_TIMEOUT);
    let phase_now = || {
        if deadline.met() {
            Phase::Streaming
        } else {
            Phase::AwaitingVideo
        }
    };
    let after_play = |e: ff::Error| {
        if stop.load(Ordering::SeqCst) {
            SessionEnd::Stopped
        } else {
            lost(phase_now(), failure_of(e, &deadline))
        }
    };
    if let Err(e) = input.play() {
        return after_play(e);
    }
    if let Err(e) = open::find_stream_info(&mut input) {
        return after_play(e);
    }
    // Interrompida pela parada, a análise dos streams pode voltar como
    // concluída: sem esta checagem, a sessão prepararia o decodificador (e o
    // dispositivo de hardware) antes de ver a parada no laço de leitura.
    if stop.load(Ordering::SeqCst) {
        return SessionEnd::Stopped;
    }

    let video = |failure| lost(Phase::AwaitingVideo, Failure::Stream(failure));
    let Some(stream) = input.streams().best(ff::media::Type::Video) else {
        return video(StreamError::NoVideo);
    };
    let stream_index = stream.index();
    let parameters = stream.parameters();
    let codec_id = parameters.id();
    if ff::decoder::find(codec_id).is_none() {
        return video(StreamError::UnsupportedCodec(codec_name(codec_id)));
    }
    let mut ctx = match ff::codec::context::Context::from_parameters(parameters) {
        Ok(c) => c,
        Err(e) => return video(StreamError::Other(redact(&e))),
    };
    let device: Option<HwDevice> = if hardware {
        hw::attach(&mut ctx, codec_id)
    } else {
        None
    };
    // Threads por fatia não acrescentam quadros de atraso, ao contrário das
    // threads por quadro.
    ctx.set_threading(ff::codec::threading::Config::kind(
        ff::codec::threading::Type::Slice,
    ));
    ctx.set_flags(ff::codec::Flags::LOW_DELAY);
    let opened = if device.is_some() && injected(config, HwFault::Open) {
        Err(ff::Error::Bug)
    } else {
        ctx.decoder().video()
    };
    let mut decoder = match opened {
        Ok(d) => d,
        // Com o dispositivo ligado, a falha pode ser do hardware: tenta de
        // novo por software antes de dar o codec como não suportado.
        Err(_) if device.is_some() => return SessionEnd::HardwareFailed,
        Err(e) => {
            return video(StreamError::UnsupportedCodec(format!(
                "{} ({})",
                codec_name(codec_id),
                redact(&e)
            )));
        }
    };

    let mut converter = Converter::default();
    let mut playing_since: Option<Instant> = None;
    let played = |since: Option<Instant>| since.map(|s| s.elapsed()).unwrap_or_default();
    // Vigilância do hardware: sem quadro dentro do prazo ou com cópias da GPU
    // falhando em sequência, a sessão volta para software.
    let mut watchdog = HwWatchdog::default();
    let mut phase = phase_now();

    loop {
        if stop.load(Ordering::SeqCst) {
            return SessionEnd::Stopped;
        }
        if device.is_some() && watchdog.should_fall_back(Instant::now()) {
            return SessionEnd::HardwareFailed;
        }
        let mut packet = ff::Packet::empty();
        match packet.read(&mut input) {
            Ok(()) => {}
            Err(_) if stop.load(Ordering::SeqCst) => return SessionEnd::Stopped,
            Err(e) => {
                return SessionEnd::Lost {
                    phase,
                    failure: failure_of(e, &deadline),
                    played_for: played(playing_since),
                };
            }
        }
        if packet.stream() != stream_index {
            continue;
        }
        if phase != Phase::Streaming {
            phase = Phase::Streaming;
            deadline.meet();
        }
        // Pacote corrompido não derruba a sessão: o decodificador se recupera
        // no próximo quadro-chave.
        if decoder.send_packet(&packet).is_err() {
            continue;
        }
        if packet.is_key() {
            watchdog.on_keyframe_sent(Instant::now());
        }
        let mut decoded = ff::frame::Video::empty();
        while decoder.receive_frame(&mut decoded).is_ok() {
            let is_hw = device
                .as_ref()
                .is_some_and(|d| decoded.format() == d.pix_fmt);
            let frame = if is_hw {
                let mut sw = ff::frame::Video::empty();
                let copied = if injected(config, HwFault::Transfer) {
                    Err(ff::Error::Bug)
                } else {
                    hw::transfer(&decoded, &mut sw)
                };
                if copied.is_err() {
                    watchdog.on_transfer_failed();
                    if watchdog.should_fall_back(Instant::now()) {
                        return SessionEnd::HardwareFailed;
                    }
                    continue;
                }
                watchdog.on_transfer_ok();
                sw
            } else {
                decoded.clone()
            };
            let Some(rgba) = converter.convert(&frame) else {
                continue;
            };
            watchdog.on_frame();
            if playing_since.is_none() {
                playing_since = Some(Instant::now());
                transports.remember(&request.display_url, transport);
                sink(PlayerEvent::Info(StreamInfo {
                    codec: codec_name(codec_id),
                    width: rgba.width,
                    height: rgba.height,
                    decode: match (&device, is_hw) {
                        (Some(d), true) => DecodeMode::Hardware(d.api.to_string()),
                        _ => DecodeMode::Software,
                    },
                    transport,
                }));
                sink(PlayerEvent::State(PlayerState::Playing));
            }
            sink(PlayerEvent::Frame(rgba));
        }
    }
}

/// Erro de leitura depois do `PLAY`: com o prazo esgotado, o erro é só o
/// efeito da interrupção pedida pelo prazo.
fn failure_of(e: ff::Error, deadline: &Deadline) -> Failure {
    if deadline.expired() {
        Failure::NoPackets
    } else {
        Failure::Ffmpeg(e)
    }
}

/// Conversão para RGBA com `swscale`, reaproveitando o contexto enquanto
/// formato e tamanho não mudam.
#[derive(Default)]
struct Converter {
    scaler: Option<(ff::software::scaling::Context, ff::format::Pixel, u32, u32)>,
}

impl Converter {
    fn convert(&mut self, frame: &ff::frame::Video) -> Option<VideoFrame> {
        let (fmt, w, h) = (frame.format(), frame.width(), frame.height());
        if w == 0 || h == 0 {
            return None;
        }
        let reuse =
            matches!(&self.scaler, Some((_, f, sw, sh)) if *f == fmt && *sw == w && *sh == h);
        if !reuse {
            let ctx = ff::software::scaling::Context::get(
                fmt,
                w,
                h,
                ff::format::Pixel::RGBA,
                w,
                h,
                ff::software::scaling::Flags::BILINEAR,
            )
            .ok()?;
            self.scaler = Some((ctx, fmt, w, h));
        }
        let (scaler, ..) = self.scaler.as_mut()?;
        let mut out = ff::frame::Video::empty();
        scaler.run(frame, &mut out).ok()?;

        let stride = out.stride(0);
        let row = w as usize * 4;
        let data = out.data(0);
        let mut rgba = Vec::with_capacity(row * h as usize);
        for y in 0..h as usize {
            rgba.extend_from_slice(&data[y * stride..y * stride + row]);
        }
        Some(VideoFrame {
            width: w,
            height: h,
            rgba,
        })
    }
}

fn codec_name(id: ff::codec::Id) -> String {
    ff::decoder::find(id)
        .map(|c| c.name().to_string())
        .unwrap_or_else(|| format!("{id:?}").to_lowercase())
}

fn redact(e: &ff::Error) -> String {
    redact_credentials(&e.to_string())
}

/// Traduz erros do FFmpeg para erros do domínio. Mensagens passam pela
/// redação de credenciais.
fn classify(e: &ff::Error) -> StreamError {
    match e {
        ff::Error::HttpUnauthorized | ff::Error::HttpForbidden => StreamError::AuthenticationFailed,
        ff::Error::HttpNotFound => {
            StreamError::Unreachable("caminho não encontrado na câmera (404)".into())
        }
        ff::Error::StreamNotFound => StreamError::NoVideo,
        ff::Error::DecoderNotFound => StreamError::UnsupportedCodec("desconhecido".into()),
        other => StreamError::Unreachable(redact(other)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifica_erros_de_autenticacao() {
        assert_eq!(
            classify(&ff::Error::HttpUnauthorized),
            StreamError::AuthenticationFailed
        );
        assert_eq!(
            classify(&ff::Error::HttpForbidden),
            StreamError::AuthenticationFailed
        );
        assert!(classify(&ff::Error::HttpNotFound).is_retryable());
        assert!(classify(&ff::Error::Other { errno: 10061 }).is_retryable());
    }

    #[test]
    fn opcoes_de_baixa_latencia() {
        let opts = open_options(&PlayerConfig::default(), Transport::Tcp);
        assert_eq!(opts.get("rtsp_transport"), Some("tcp"));
        assert_eq!(opts.get("initial_pause"), Some("1"));
        assert_eq!(opts.get("fflags"), Some("nobuffer"));
        assert_eq!(opts.get("flags"), Some("low_delay"));
        assert_eq!(opts.get("timeout"), Some("5000000"));
        assert_eq!(opts.get("reorder_queue_size"), None, "só no UDP");

        let udp = open_options(&PlayerConfig::default(), Transport::Udp);
        assert_eq!(udp.get("rtsp_transport"), Some("udp"));
        assert_eq!(udp.get("initial_pause"), Some("1"));
        assert_eq!(udp.get("fflags"), Some("nobuffer"));
        assert_eq!(udp.get("timeout"), Some("5000000"));
        assert_eq!(udp.get("reorder_queue_size"), Some("128"));
        assert_eq!(udp.get("max_delay"), Some("100000"));
    }

    #[test]
    fn espera_interrompida_pela_parada() {
        let stop = AtomicBool::new(true);
        let t = Instant::now();
        assert!(!sleep_unless_stopped(Duration::from_secs(5), &stop));
        assert!(t.elapsed() < Duration::from_millis(200));
    }

    // Decisão de fallback, sem FFmpeg nem relógio real.

    const SEG: Duration = Duration::from_secs(1);

    #[test]
    fn sem_quadro_chave_o_prazo_nao_corre() {
        // GOP longo: pacotes chegam, mas sem quadro-chave nada é decodificável.
        let w = HwWatchdog::default();
        let t0 = Instant::now();
        assert!(!w.should_fall_back(t0 + 60 * SEG));
    }

    #[test]
    fn prazo_conta_a_partir_do_quadro_chave() {
        let mut w = HwWatchdog::default();
        let t0 = Instant::now();
        // Quadro-chave chega 20 s depois do primeiro pacote (GOP longo).
        let key = t0 + 20 * SEG;
        w.on_keyframe_sent(key);
        assert!(!w.should_fall_back(key + HW_FIRST_FRAME_TIMEOUT));
        assert!(w.should_fall_back(key + HW_FIRST_FRAME_TIMEOUT + SEG));
    }

    #[test]
    fn quadros_chave_seguintes_nao_reiniciam_o_prazo() {
        let mut w = HwWatchdog::default();
        let t0 = Instant::now();
        w.on_keyframe_sent(t0);
        w.on_keyframe_sent(t0 + 5 * SEG);
        assert!(w.should_fall_back(t0 + HW_FIRST_FRAME_TIMEOUT + SEG));
    }

    #[test]
    fn quadro_entregue_cancela_o_prazo() {
        let mut w = HwWatchdog::default();
        let t0 = Instant::now();
        w.on_keyframe_sent(t0);
        w.on_frame();
        assert!(!w.should_fall_back(t0 + 60 * SEG));
    }

    #[test]
    fn falhas_seguidas_de_copia_caem_para_software() {
        let mut w = HwWatchdog::default();
        let now = Instant::now();
        for _ in 1..MAX_TRANSFER_FAILURES {
            w.on_transfer_failed();
            assert!(!w.should_fall_back(now));
        }
        w.on_transfer_failed();
        assert!(w.should_fall_back(now));
    }

    #[test]
    fn copia_bem_sucedida_zera_as_falhas() {
        let mut w = HwWatchdog::default();
        let now = Instant::now();
        w.on_frame();
        for _ in 0..3 {
            for _ in 1..MAX_TRANSFER_FAILURES {
                w.on_transfer_failed();
            }
            w.on_transfer_ok();
        }
        assert!(!w.should_fall_back(now));
    }

    // Fallback para software com a câmera falsa (`RTSP_TEST_BASE`, veja
    // `tests/fake_camera.rs`). Ficam aqui porque a falha simulada só existe
    // nos testes do crate.

    fn camera_base() -> Option<String> {
        let base = std::env::var("RTSP_TEST_BASE").ok()?;
        crate::init().unwrap();
        hw::warm_up();
        Some(base.trim_end_matches('/').to_string())
    }

    /// Reproduz `/h264` e devolve o modo de decodificação informado e os
    /// eventos de estado vistos até o primeiro quadro.
    fn decode_mode(base: &str, config: PlayerConfig) -> (DecodeMode, Vec<PlayerState>) {
        use rtsp_viewer_core::domain::{CameraId, RtspUrl};
        use std::sync::{Mutex, mpsc};

        let url = RtspUrl::parse(&format!("{base}/h264")).unwrap().url;
        let request = StreamRequest {
            camera_id: CameraId::generate(),
            url: url.with_credentials(None, None),
            display_url: url.to_string(),
        };
        let (tx, rx) = mpsc::channel();
        let tx = Mutex::new(tx);
        let mut handle = FfmpegPlayer::new(config).start(
            request,
            Box::new(move |e| {
                let _ = tx.lock().unwrap().send(e);
            }),
        );
        let deadline = Instant::now() + Duration::from_secs(20);
        let mut states = vec![];
        let mut info = None;
        while let Some(left) = deadline.checked_duration_since(Instant::now()) {
            match rx.recv_timeout(left) {
                Ok(PlayerEvent::Info(i)) => info = Some(i),
                Ok(PlayerEvent::State(s)) => states.push(s),
                Ok(PlayerEvent::Frame(f)) => {
                    assert_eq!(f.rgba.len(), (f.width * f.height * 4) as usize);
                    break;
                }
                Err(_) => break,
            }
        }
        handle.stop();
        let info = info.unwrap_or_else(|| panic!("sem vídeo; estados: {states:?}"));
        (info.decode, states)
    }

    fn assert_falls_back(fault: HwFault) {
        let Some(base) = camera_base() else {
            eprintln!("RTSP_TEST_BASE não definida: teste ignorado");
            return;
        };
        let (normal, _) = decode_mode(&base, PlayerConfig::default());
        if normal == DecodeMode::Software {
            eprintln!("sem decodificação por hardware nesta máquina: fallback não exercitado");
            return;
        }
        let config = PlayerConfig {
            fault: Some(fault),
            ..Default::default()
        };
        let (mode, states) = decode_mode(&base, config);
        assert_eq!(mode, DecodeMode::Software, "estados: {states:?}");
        // A troca é transparente: sem erro nem reconexão para o usuário.
        assert!(
            states
                .iter()
                .all(|s| matches!(s, PlayerState::Connecting | PlayerState::Playing)),
            "estados: {states:?}"
        );
    }

    #[test]
    fn falha_ao_abrir_decodificador_de_hardware_cai_para_software() {
        assert_falls_back(HwFault::Open);
    }

    #[test]
    fn falhas_seguidas_de_copia_da_gpu_caem_para_software() {
        assert_falls_back(HwFault::Transfer);
    }

    // Decisão da reserva UDP (design D3), sem FFmpeg nem rede.

    fn switches(phase: Phase, e: ff::Error) -> bool {
        should_switch_transport(phase, &Failure::Ffmpeg(e))
    }

    #[test]
    fn recusa_do_transporte_no_setup_troca_de_transporte() {
        // 461 "Unsupported Transport": o FFmpeg devolve EPROTONOSUPPORT.
        let protocol = ff::Error::Other {
            errno: ff::ffi::EPROTONOSUPPORT,
        };
        assert!(switches(Phase::Setup, protocol));
        for status in [
            ff::Error::HttpBadRequest,
            ff::Error::HttpOther4xx,
            ff::Error::HttpServerError,
            ff::Error::InvalidData,
        ] {
            assert!(switches(Phase::Setup, status), "{status:?}");
        }
    }

    #[test]
    fn conexao_fechada_depois_do_describe_troca_de_transporte() {
        assert!(switches(Phase::Setup, ff::Error::Eof));
        let reset = ff::Error::Other {
            errno: ff::ffi::ECONNRESET,
        };
        assert!(switches(Phase::Setup, reset));
    }

    #[test]
    fn autenticacao_e_caminho_inexistente_nao_trocam_de_transporte() {
        for phase in [Phase::Setup, Phase::AwaitingVideo] {
            for e in [
                ff::Error::HttpUnauthorized,
                ff::Error::HttpForbidden,
                ff::Error::HttpNotFound,
            ] {
                assert!(!switches(phase, e), "{phase:?} {e:?}");
            }
        }
    }

    #[test]
    fn sem_video_e_codec_nao_suportado_nao_trocam_de_transporte() {
        for failure in [
            Failure::Stream(StreamError::NoVideo),
            Failure::Stream(StreamError::UnsupportedCodec("mjpeg".into())),
        ] {
            assert!(!should_switch_transport(Phase::AwaitingVideo, &failure));
        }
        for e in [ff::Error::StreamNotFound, ff::Error::DecoderNotFound] {
            assert!(!switches(Phase::AwaitingVideo, e), "{e:?}");
        }
    }

    #[test]
    fn porta_fechada_e_camera_desligada_nao_trocam_de_transporte() {
        // O RTSP usa TCP nos dois transportes: sem conexão, o UDP não ajuda.
        for errno in [
            ff::ffi::ECONNREFUSED,
            ff::ffi::ETIMEDOUT,
            10061, // WSAECONNREFUSED
            10060, // WSAETIMEDOUT
        ] {
            assert!(
                !switches(Phase::Setup, ff::Error::Other { errno }),
                "{errno}"
            );
        }
        assert!(!switches(Phase::Setup, ff::Error::Exit));
    }

    #[test]
    fn sem_pacotes_depois_do_play_troca_de_transporte() {
        assert!(should_switch_transport(
            Phase::AwaitingVideo,
            &Failure::NoPackets
        ));
        // Conexão perdida antes do primeiro pacote também.
        assert!(switches(Phase::AwaitingVideo, ff::Error::Eof));
        let timeout = ff::Error::Other {
            errno: ff::ffi::ETIMEDOUT,
        };
        assert!(switches(Phase::AwaitingVideo, timeout));
    }

    #[test]
    fn depois_do_primeiro_pacote_nada_troca_de_transporte() {
        for failure in [
            Failure::NoPackets,
            Failure::Ffmpeg(ff::Error::Eof),
            Failure::Ffmpeg(ff::Error::HttpOther4xx),
        ] {
            assert!(!should_switch_transport(Phase::Streaming, &failure));
        }
    }

    #[test]
    fn mensagens_das_falhas() {
        assert_eq!(
            Failure::NoPackets.into_error(),
            StreamError::Unreachable("nenhum pacote de vídeo em 5 s".into())
        );
        assert_eq!(
            Failure::Ffmpeg(ff::Error::Eof).into_error(),
            StreamError::Unreachable("a câmera encerrou o stream".into())
        );
        assert_eq!(
            Failure::Ffmpeg(ff::Error::HttpUnauthorized).into_error(),
            StreamError::AuthenticationFailed
        );
        assert!(Failure::NoPackets.into_error().is_retryable());
    }

    #[test]
    fn prazo_do_primeiro_pacote() {
        let d = Deadline::new();
        assert!(!d.expired(), "sem prazo antes do PLAY");
        d.start(Duration::ZERO);
        assert!(d.expired());
        assert!(d.running() && !d.met());
        d.meet();
        assert!(!d.expired(), "o primeiro pacote cancela o prazo");
        assert!(!d.running() && d.met());

        let d = Deadline::new();
        d.start(Duration::from_secs(60));
        assert!(!d.expired() && d.running());
    }

    #[test]
    fn memoria_do_transporte_por_url_e_compartilhada_entre_clones() {
        let player = FfmpegPlayer::default();
        let clone = player.clone();
        assert_eq!(player.transports.get("rtsp://h/onvif1"), None);
        clone.transports.remember("rtsp://h/onvif1", Transport::Udp);
        assert_eq!(
            player.transports.get("rtsp://h/onvif1"),
            Some(Transport::Udp)
        );
        assert_eq!(player.transports.get("rtsp://h/onvif2"), None);
        // Um player novo (app reaberto) começa sem memória.
        assert_eq!(
            FfmpegPlayer::default().transports.get("rtsp://h/onvif1"),
            None
        );
    }

    // Reserva UDP contra um servidor RTSP falso, sem Docker: cobre o que o
    // MediaMTX não imita (aceitar o PLAY por TCP e não mandar nada, fechar no
    // SETUP).
    use crate::fake_rtsp::{SLOW_PACKET_INTERVAL, TcpSetup, fake_rtsp};

    /// Abre `url` com o registro de tentativas ligado e espera o primeiro
    /// `Reconnecting` ou `Failed`. Devolve os transportes tentados, os estados
    /// e o tempo até lá.
    fn attempts_until_retry(
        player: &FfmpegPlayer,
        url: &str,
    ) -> (Vec<Transport>, Vec<PlayerState>, Duration) {
        use rtsp_viewer_core::domain::{CameraId, RtspUrl};
        use std::sync::mpsc;

        let attempts = player.config.attempts.clone().unwrap();
        attempts.lock().unwrap().clear();
        let parsed = RtspUrl::parse(url).unwrap().url;
        let request = StreamRequest {
            camera_id: CameraId::generate(),
            url: parsed.with_credentials(None, None),
            display_url: parsed.to_string(),
        };
        let (tx, rx) = mpsc::channel();
        let tx = Mutex::new(tx);
        let t = Instant::now();
        let mut handle = player.start(
            request,
            Box::new(move |e| {
                let _ = tx.lock().unwrap().send(e);
            }),
        );
        let mut states = vec![];
        while let Ok(e) = rx.recv_timeout(Duration::from_secs(20)) {
            if let PlayerEvent::State(s) = e {
                let end = matches!(s, PlayerState::Reconnecting { .. } | PlayerState::Failed(_));
                states.push(s);
                if end {
                    break;
                }
            }
        }
        let elapsed = t.elapsed();
        handle.stop();
        let tried = attempts.lock().unwrap().clone();
        (tried, states, elapsed)
    }

    fn logging_player() -> FfmpegPlayer {
        crate::init().unwrap();
        FfmpegPlayer::new(PlayerConfig {
            hardware_decoding: false,
            attempts: Some(Arc::new(Mutex::new(vec![]))),
            ..Default::default()
        })
    }

    #[test]
    fn camera_aceita_tcp_e_nao_manda_video_tenta_udp_depois_de_5_s() {
        let (url, log) = fake_rtsp(TcpSetup::AcceptSilent);
        let (tried, states, elapsed) = attempts_until_retry(&logging_player(), &url);
        assert_eq!(
            tried,
            [Transport::Tcp, Transport::Udp],
            "estados: {states:?}"
        );
        let log = log.lock().unwrap().clone();
        assert!(
            log.windows(2).any(|w| w == ["SETUP tcp", "PLAY"]),
            "o TCP chegou ao PLAY: {log:?}"
        );
        assert!(log.contains(&"SETUP udp".to_string()), "{log:?}");
        assert!(
            elapsed >= NO_PACKET_TIMEOUT,
            "a troca espera os 5 s sem pacotes: {elapsed:?}"
        );
        assert!(elapsed < NO_PACKET_TIMEOUT * 3, "{elapsed:?}");
        // Sem UDP também, segue a reconexão normal, retentável.
        assert!(
            matches!(states.last(), Some(PlayerState::Reconnecting { .. })),
            "{states:?}"
        );
    }

    #[test]
    fn camera_tcp_lenta_com_pacotes_chegando_nao_tenta_udp() {
        use rtsp_viewer_core::domain::{CameraId, RtspUrl};
        use std::sync::mpsc;

        // Poucos quadros por segundo e sem taxa de quadros conhecida: a
        // análise dos streams junta 30 quadros antes de terminar, mais de 5 s
        // depois do `PLAY`. Pacotes chegando não são "sem pacotes".
        let (url, log) = fake_rtsp(TcpSetup::AcceptSlow);
        assert!(SLOW_PACKET_INTERVAL * 30 > NO_PACKET_TIMEOUT);
        let player = logging_player();
        let attempts = player.config.attempts.clone().unwrap();
        let parsed = RtspUrl::parse(&url).unwrap().url;
        let request = StreamRequest {
            camera_id: CameraId::generate(),
            url: parsed.with_credentials(None, None),
            display_url: parsed.to_string(),
        };
        // Instante tomado na thread do player, como no teste de parada abaixo.
        let (tx, rx) = mpsc::channel();
        let tx = Mutex::new(tx);
        let mut handle = player.start(
            request,
            Box::new(move |e| {
                let _ = tx.lock().unwrap().send((e, Instant::now()));
            }),
        );
        let until = Instant::now() + NO_PACKET_TIMEOUT + Duration::from_secs(4);
        let mut states = vec![];
        while let Some(left) = until.checked_duration_since(Instant::now()) {
            if let Ok((PlayerEvent::State(s), _)) = rx.recv_timeout(left) {
                states.push(s);
            }
        }
        assert_eq!(states, [PlayerState::Connecting], "sem erro nem reconexão");
        assert_eq!(*attempts.lock().unwrap(), [Transport::Tcp]);
        let seen = log.lock().unwrap().clone();
        assert!(!seen.contains(&"SETUP udp".to_string()), "{seen:?}");

        // Parar continua encerrando em até 1 s.
        let t = Instant::now();
        handle.stop();
        let stopped_at = loop {
            match rx.recv_timeout(Duration::from_secs(10)) {
                Ok((PlayerEvent::State(PlayerState::Stopped), at)) => break at,
                Ok(_) => {}
                Err(_) => panic!("não parou"),
            }
        };
        assert!(
            stopped_at - t < Duration::from_secs(1),
            "não parou em 1 s: {:?}",
            stopped_at - t
        );
    }

    #[test]
    fn conexao_fechada_no_setup_tcp_tenta_udp_na_hora() {
        let (url, log) = fake_rtsp(TcpSetup::Close);
        let (tried, states, elapsed) = attempts_until_retry(&logging_player(), &url);
        assert_eq!(
            tried,
            [Transport::Tcp, Transport::Udp],
            "estados: {states:?}"
        );
        assert!(
            log.lock().unwrap().contains(&"SETUP udp".to_string()),
            "{log:?}"
        );
        assert!(elapsed < Duration::from_secs(3), "sem espera: {elapsed:?}");
    }

    #[test]
    fn porta_rtsp_fechada_nao_tenta_udp() {
        let port = std::net::TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        let url = format!("rtsp://127.0.0.1:{port}/x");
        let (tried, states, _) = attempts_until_retry(&logging_player(), &url);
        assert_eq!(tried, [Transport::Tcp], "estados: {states:?}");
        assert!(
            matches!(states.last(), Some(PlayerState::Reconnecting { .. })),
            "{states:?}"
        );
    }

    #[test]
    fn parar_durante_a_espera_por_pacotes_encerra_em_ate_1s() {
        use rtsp_viewer_core::domain::{CameraId, RtspUrl};
        use std::sync::mpsc;

        let (url, log) = fake_rtsp(TcpSetup::AcceptSilent);
        let parsed = RtspUrl::parse(&url).unwrap().url;
        let request = StreamRequest {
            camera_id: CameraId::generate(),
            url: parsed.with_credentials(None, None),
            display_url: parsed.to_string(),
        };
        // O instante do `Stopped` é tomado na thread do player, quando ele
        // emite o evento: a garantia de 1 s é da parada, não da entrega do
        // evento à thread do teste, que concorre com os demais testes.
        let (tx, rx) = mpsc::channel();
        let tx = Mutex::new(tx);
        let mut handle = logging_player().start(
            request,
            Box::new(move |e| {
                let _ = tx.lock().unwrap().send((e, Instant::now()));
            }),
        );
        // Espera o PLAY por TCP: o player está no prazo dos 5 s.
        let t = Instant::now();
        while !log.lock().unwrap().contains(&"PLAY".to_string()) {
            assert!(t.elapsed() < Duration::from_secs(5), "sem PLAY");
            thread::sleep(Duration::from_millis(20));
        }
        thread::sleep(Duration::from_millis(300));
        let t = Instant::now();
        handle.stop();
        let stopped_at = loop {
            match rx.recv_timeout(Duration::from_secs(10)) {
                Ok((PlayerEvent::State(PlayerState::Stopped), at)) => break at,
                Ok(_) => {}
                Err(_) => panic!("não parou"),
            }
        };
        assert!(
            stopped_at - t < Duration::from_secs(1),
            "não parou em 1 s: {:?}",
            stopped_at - t
        );
        assert!(
            !log.lock().unwrap().contains(&"SETUP udp".to_string()),
            "parar não inicia a reserva"
        );
    }

    // Câmera falsa só UDP (`RTSP_TEST_UDP_BASE`, por exemplo
    // `rtsp://localhost:8556`, usuário admin e senha fictícia yoosee123).

    fn udp_camera() -> Option<String> {
        let base = std::env::var("RTSP_TEST_UDP_BASE").ok()?;
        crate::init().unwrap();
        let base = base
            .trim_end_matches('/')
            .replacen("rtsp://", "rtsp://admin:yoosee123@", 1);
        Some(base)
    }

    #[test]
    fn camera_so_udp_abre_por_udp_e_reabrir_comeca_por_udp() {
        let Some(base) = udp_camera() else {
            eprintln!("RTSP_TEST_UDP_BASE não definida: teste ignorado");
            return;
        };
        let player = logging_player();
        let url = format!("{base}/onvif1");
        let (_, info, tried) = first_info(&player, &url);
        assert_eq!(tried, [Transport::Tcp, Transport::Udp]);
        assert_eq!(info.transport, Transport::Udp);
        assert_eq!((info.width, info.height), (1280, 720));

        // O mesmo player (app aberto) lembra o UDP.
        let (_, info, tried) = first_info(&player, &url);
        assert_eq!(tried, [Transport::Udp], "começa pelo transporte lembrado");
        assert_eq!(info.transport, Transport::Udp);
    }

    #[test]
    fn camera_tcp_nao_tenta_udp() {
        let Ok(base) = std::env::var("RTSP_TEST_BASE") else {
            eprintln!("RTSP_TEST_BASE não definida: teste ignorado");
            return;
        };
        let player = logging_player();
        let url = format!("{}/h264", base.trim_end_matches('/'));
        let (states, info, tried) = first_info(&player, &url);
        assert_eq!(tried, [Transport::Tcp], "estados: {states:?}");
        assert_eq!(info.transport, Transport::Tcp);
    }

    /// Abre `url` (com credenciais) e espera o primeiro `Info`. Devolve os
    /// estados vistos, o `Info` e os transportes tentados.
    fn first_info(
        player: &FfmpegPlayer,
        url: &str,
    ) -> (Vec<PlayerState>, StreamInfo, Vec<Transport>) {
        use rtsp_viewer_core::domain::{CameraId, RtspUrl};
        use std::sync::mpsc;

        let attempts = player.config.attempts.clone().unwrap();
        attempts.lock().unwrap().clear();
        let parsed = RtspUrl::parse(url).unwrap();
        let request = StreamRequest {
            camera_id: CameraId::generate(),
            url: parsed
                .url
                .with_credentials(parsed.username.as_deref(), parsed.password.as_ref()),
            display_url: parsed.url.to_string(),
        };
        let (tx, rx) = mpsc::channel();
        let tx = Mutex::new(tx);
        let mut handle = player.start(
            request,
            Box::new(move |e| {
                let _ = tx.lock().unwrap().send(e);
            }),
        );
        let mut states = vec![];
        let mut info = None;
        while let Ok(e) = rx.recv_timeout(Duration::from_secs(20)) {
            match e {
                PlayerEvent::Info(i) => {
                    info = Some(i);
                    break;
                }
                PlayerEvent::State(s) => states.push(s),
                PlayerEvent::Frame(_) => {}
            }
        }
        handle.stop();
        let info = info.unwrap_or_else(|| panic!("sem vídeo; estados: {states:?}"));
        let tried = attempts.lock().unwrap().clone();
        (states, info, tried)
    }
}

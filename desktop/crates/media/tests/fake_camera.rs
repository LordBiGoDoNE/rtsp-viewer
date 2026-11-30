//! Testes do player contra a câmera falsa (`test-camera/`).
//!
//! Rodam quando `RTSP_TEST_BASE` está definida (por exemplo
//! `rtsp://localhost:8554`); sem ela, cada teste avisa e passa. O teste de
//! queda e retorno também precisa de `RTSP_TEST_COMPOSE` (caminho do
//! `compose.yaml`), porque para e religa um publicador com `docker compose`.
//! Os testes da câmera só UDP rodam quando `RTSP_TEST_UDP_BASE` está definida
//! (por exemplo `rtsp://localhost:8556`).

use std::io::{self, Read, Write};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::process::Command;
use std::sync::mpsc::{Receiver, channel};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use rtsp_viewer_core::application::ports::{
    DecodeMode, PlaybackHandle, PlayerEvent, PlayerState, StreamError, StreamInfo, StreamPlayer,
    StreamRequest, Transport,
};
use rtsp_viewer_core::domain::{CameraId, Password, RtspUrl};
use rtsp_viewer_media::{FfmpegPlayer, PlayerConfig};

fn base() -> Option<String> {
    let base = std::env::var("RTSP_TEST_BASE").ok()?;
    rtsp_viewer_media::init().unwrap();
    // Como o app faz quando o usuário aponta para uma câmera (`prepare`): o
    // dispositivo de hardware fica pronto antes da primeira câmera.
    rtsp_viewer_media::warm_up_hardware();
    Some(base.trim_end_matches('/').to_string())
}

macro_rules! require_camera {
    () => {
        match base() {
            Some(b) => b,
            None => {
                eprintln!("RTSP_TEST_BASE não definida: teste ignorado");
                return;
            }
        }
    };
}

fn request(url: &str, user: Option<&str>, password: Option<&str>) -> StreamRequest {
    let parsed = RtspUrl::parse(url).unwrap();
    let password = password.map(Password::new);
    StreamRequest {
        camera_id: CameraId::generate(),
        url: parsed.url.with_credentials(user, password.as_ref()),
        display_url: parsed.url.to_string(),
    }
}

fn start(
    config: PlayerConfig,
    req: StreamRequest,
) -> (Box<dyn PlaybackHandle>, Receiver<PlayerEvent>) {
    let (tx, rx) = channel();
    let tx = std::sync::Mutex::new(tx);
    let handle = FfmpegPlayer::new(config).start(
        req,
        Box::new(move |e| {
            let _ = tx.lock().unwrap().send(e);
        }),
    );
    (handle, rx)
}

/// Espera um evento que satisfaça `pred`, até `timeout`.
fn wait_for(
    rx: &Receiver<PlayerEvent>,
    timeout: Duration,
    mut pred: impl FnMut(&PlayerEvent) -> bool,
) -> Option<PlayerEvent> {
    let deadline = Instant::now() + timeout;
    while let Some(left) = deadline.checked_duration_since(Instant::now()) {
        match rx.recv_timeout(left) {
            Ok(e) if pred(&e) => return Some(e),
            Ok(_) => continue,
            Err(_) => return None,
        }
    }
    None
}

fn assert_plays(base: &str, path: &str, codec: &str, config: PlayerConfig) -> DecodeMode {
    let (mut handle, rx) = start(config, request(&format!("{base}/{path}"), None, None));
    let t = Instant::now();
    let info = wait_for(&rx, Duration::from_secs(10), |e| {
        matches!(e, PlayerEvent::Info(_))
    })
    .unwrap_or_else(|| panic!("sem vídeo em /{path}"));
    let PlayerEvent::Info(info) = info else {
        unreachable!()
    };
    assert_eq!(info.codec, codec);
    assert_eq!((info.width, info.height), (1280, 720));
    assert_eq!(info.transport, Transport::Tcp, "câmera que aceita TCP");
    let frame = wait_for(&rx, Duration::from_secs(5), |e| {
        matches!(e, PlayerEvent::Frame(_))
    })
    .expect("quadro depois do Info");
    let PlayerEvent::Frame(frame) = frame else {
        unreachable!()
    };
    assert_eq!(frame.rgba.len(), 1280 * 720 * 4);
    eprintln!(
        "/{path}: primeira imagem em {:?}, decodificação {}",
        t.elapsed(),
        info.decode
    );
    handle.stop();
    wait_for(&rx, Duration::from_secs(2), |e| {
        *e == PlayerEvent::State(PlayerState::Stopped)
    })
    .expect("parada confirmada");
    info.decode
}

#[test]
fn reproduz_h264() {
    let base = require_camera!();
    assert_plays(&base, "h264", "h264", PlayerConfig::default());
}

#[test]
fn reproduz_h265() {
    let base = require_camera!();
    assert_plays(&base, "h265", "hevc", PlayerConfig::default());
}

#[test]
fn reproduz_por_software_quando_hardware_desligado() {
    let base = require_camera!();
    let config = PlayerConfig {
        hardware_decoding: false,
        ..Default::default()
    };
    assert_eq!(
        assert_plays(&base, "h264", "h264", config),
        DecodeMode::Software
    );
}

#[test]
fn autenticacao_recusada_nao_reconecta() {
    let base = require_camera!();
    let (_handle, rx) = start(
        PlayerConfig::default(),
        request(&format!("{base}/auth"), Some("teste"), Some("errada")),
    );
    let mut events = vec![];
    let failed = wait_for(&rx, Duration::from_secs(10), |e| {
        events.push(e.clone());
        matches!(e, PlayerEvent::State(PlayerState::Failed(_)))
    });
    assert_eq!(
        failed,
        Some(PlayerEvent::State(PlayerState::Failed(
            StreamError::AuthenticationFailed
        ))),
        "eventos: {events:?}"
    );
    assert!(
        !events
            .iter()
            .any(|e| matches!(e, PlayerEvent::State(PlayerState::Reconnecting { .. })))
    );
}

#[test]
fn autenticacao_correta_reproduz() {
    let base = require_camera!();
    let (mut handle, rx) = start(
        PlayerConfig::default(),
        request(&format!("{base}/auth"), Some("teste"), Some("teste123")),
    );
    assert!(
        wait_for(&rx, Duration::from_secs(10), |e| matches!(
            e,
            PlayerEvent::Frame(_)
        ))
        .is_some()
    );
    handle.stop();
}

#[test]
fn parar_durante_conexao_pendente_encerra_em_ate_1s() {
    // Endereço sem rota: a conexão fica pendente até o timeout de socket.
    let (mut handle, rx) = start(
        PlayerConfig::default(),
        request("rtsp://10.255.255.1:554/x", None, None),
    );
    assert_eq!(
        rx.recv_timeout(Duration::from_secs(1)).ok(),
        Some(PlayerEvent::State(PlayerState::Connecting))
    );
    std::thread::sleep(Duration::from_millis(300));
    let t = Instant::now();
    handle.stop();
    let stopped = wait_for(&rx, Duration::from_secs(1), |e| {
        *e == PlayerEvent::State(PlayerState::Stopped)
    });
    assert!(stopped.is_some(), "não parou em 1 s");
    eprintln!("parada em {:?}", t.elapsed());
}

#[test]
fn descartar_o_handle_para_a_reproducao() {
    let (handle, rx) = start(
        PlayerConfig::default(),
        request("rtsp://10.255.255.1:554/x", None, None),
    );
    drop(handle);
    assert!(
        wait_for(&rx, Duration::from_secs(1), |e| *e
            == PlayerEvent::State(PlayerState::Stopped))
        .is_some()
    );
}

#[test]
fn queda_e_retorno_da_camera() {
    let base = require_camera!();
    let Ok(compose) = std::env::var("RTSP_TEST_COMPOSE") else {
        eprintln!("RTSP_TEST_COMPOSE não definida: teste ignorado");
        return;
    };
    let docker = |action: &str| {
        let ok = Command::new("docker")
            .args(["compose", "-f", &compose, action, "pub-queda"])
            .status()
            .map(|s| s.success())
            .unwrap_or(false);
        assert!(ok, "docker compose {action} pub-queda falhou");
    };
    docker("start");
    let (mut handle, rx) = start(
        PlayerConfig::default(),
        request(&format!("{base}/queda"), None, None),
    );
    let playing = |rx: &Receiver<PlayerEvent>, secs| {
        wait_for(rx, Duration::from_secs(secs), |e| {
            *e == PlayerEvent::State(PlayerState::Playing)
        })
        .is_some()
    };
    // O publicador pode estar subindo: a primeira reprodução pode passar por
    // reconexões.
    assert!(playing(&rx, 30), "não reproduziu antes da queda");

    docker("stop");
    let reconnecting = wait_for(&rx, Duration::from_secs(15), |e| {
        matches!(e, PlayerEvent::State(PlayerState::Reconnecting { .. }))
    });
    assert!(reconnecting.is_some(), "não indicou reconexão após a queda");

    docker("start");
    assert!(playing(&rx, 45), "não voltou a reproduzir após o retorno");
    handle.stop();
}

// Câmera falsa só UDP, que imita uma Yoosee (`mediamtx-udp`).

fn udp_base() -> Option<String> {
    let base = std::env::var("RTSP_TEST_UDP_BASE").ok()?;
    rtsp_viewer_media::init().unwrap();
    Some(base.trim_end_matches('/').to_string())
}

macro_rules! require_udp_camera {
    () => {
        match udp_base() {
            Some(b) => b,
            None => {
                eprintln!("RTSP_TEST_UDP_BASE não definida: teste ignorado");
                return;
            }
        }
    };
}

/// Abre um caminho da câmera só UDP e devolve o `Info` e os estados vistos
/// até ele.
fn plays_over_udp(base: &str, path: &str) -> (StreamInfo, Vec<PlayerState>) {
    let (mut handle, rx) = start(
        PlayerConfig::default(),
        request(&format!("{base}/{path}"), Some("admin"), Some("yoosee123")),
    );
    let t = Instant::now();
    let mut states = vec![];
    let info = wait_for(&rx, Duration::from_secs(15), |e| {
        if let PlayerEvent::State(s) = e {
            states.push(s.clone());
        }
        matches!(e, PlayerEvent::Info(_))
    });
    let Some(PlayerEvent::Info(info)) = info else {
        panic!("sem vídeo em /{path}; estados: {states:?}");
    };
    assert!(
        wait_for(&rx, Duration::from_secs(5), |e| matches!(
            e,
            PlayerEvent::Frame(_)
        ))
        .is_some(),
        "quadro depois do Info"
    );
    eprintln!("/{path} por UDP: primeira imagem em {:?}", t.elapsed());
    handle.stop();
    (info, states)
}

#[test]
fn camera_so_udp_reproduz_por_udp() {
    let base = require_udp_camera!();
    let (info, states) = plays_over_udp(&base, "onvif1");
    assert_eq!(info.transport, Transport::Udp);
    assert_eq!(info.codec, "h264");
    assert_eq!((info.width, info.height), (1280, 720));
    // A troca de transporte é transparente: sem erro nem reconexão.
    assert!(
        states
            .iter()
            .all(|s| matches!(s, PlayerState::Connecting | PlayerState::Playing)),
        "estados: {states:?}"
    );
}

#[test]
fn secundario_da_camera_so_udp_reproduz_por_udp() {
    let base = require_udp_camera!();
    let (info, _) = plays_over_udp(&base, "onvif2");
    assert_eq!(info.transport, Transport::Udp);
    assert_eq!((info.width, info.height), (640, 360));
}

/// Conexões e métodos RTSP vistos pelo repassador de `rtsp_tap`.
#[derive(Default)]
struct Tap {
    connections: usize,
    methods: Vec<String>,
}

/// Repassador TCP em `127.0.0.1` para o servidor RTSP de `base`; devolve a
/// base que passa por ele e o registro das conexões abertas pelo cliente e
/// dos métodos que ele pediu. Com a câmera só UDP, o cliente só manda texto
/// RTSP pela conexão TCP.
fn rtsp_tap(base: &str) -> (String, Arc<Mutex<Tap>>) {
    let target = base
        .trim_start_matches("rtsp://")
        .split('/')
        .next()
        .unwrap()
        .to_string();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let tapped = format!("rtsp://{}", listener.local_addr().unwrap());
    let tap = Arc::new(Mutex::new(Tap::default()));
    let log = tap.clone();
    thread::spawn(move || {
        for client in listener.incoming() {
            let Ok(mut client) = client else { return };
            let Ok(mut server) = TcpStream::connect(&target) else {
                return;
            };
            log.lock().unwrap().connections += 1;
            let (mut client_out, mut server_in) =
                (client.try_clone().unwrap(), server.try_clone().unwrap());
            thread::spawn(move || {
                let _ = io::copy(&mut server_in, &mut client_out);
                let _ = client_out.shutdown(Shutdown::Both);
            });
            let log = log.clone();
            thread::spawn(move || {
                let mut pending = String::new();
                let mut buf = [0u8; 4096];
                while let Ok(n @ 1..) = client.read(&mut buf) {
                    if server.write_all(&buf[..n]).is_err() {
                        break;
                    }
                    pending.push_str(&String::from_utf8_lossy(&buf[..n]));
                    while let Some(end) = pending.find("\r\n") {
                        let line: String = pending.drain(..end + 2).collect();
                        if let Some((method, _)) = line.split_once(" rtsp://") {
                            log.lock().unwrap().methods.push(method.to_string());
                        }
                    }
                }
                let _ = server.shutdown(Shutdown::Both);
            });
        }
    });
    (tapped, tap)
}

#[test]
fn senha_errada_na_camera_so_udp_falha_sem_reconectar() {
    let base = require_udp_camera!();
    // O repassador prova que não houve outra tentativa: o tempo não serve
    // de indício, porque o MediaMTX atrasa a recusa de uma senha errada por
    // um tempo aleatório (de zero a cerca de 4 s, medido).
    let (base, tap) = rtsp_tap(&base);
    let (_handle, rx) = start(
        PlayerConfig::default(),
        request(&format!("{base}/onvif1"), Some("admin"), Some("errada")),
    );
    let mut events = vec![];
    let failed = wait_for(&rx, Duration::from_secs(15), |e| {
        events.push(e.clone());
        matches!(e, PlayerEvent::State(PlayerState::Failed(_)))
    });
    assert_eq!(
        failed,
        Some(PlayerEvent::State(PlayerState::Failed(
            StreamError::AuthenticationFailed
        ))),
        "eventos: {events:?}"
    );
    assert_eq!(
        StreamError::AuthenticationFailed.to_string(),
        "Usuário ou senha inválidos."
    );
    assert!(
        !events
            .iter()
            .any(|e| matches!(e, PlayerEvent::State(PlayerState::Reconnecting { .. }))),
        "eventos: {events:?}"
    );
    // A recusa vem no DESCRIBE: uma conexão só, sem `SETUP` nem `PLAY`, ou
    // seja, sem tentar o outro transporte e sem esperar o prazo sem pacotes.
    // O `Failed` só sai depois de uma eventual segunda tentativa, então o
    // registro já está completo.
    let tap = tap.lock().unwrap();
    assert_eq!(tap.connections, 1, "métodos: {:?}", tap.methods);
    assert!(
        tap.methods.iter().any(|m| m == "DESCRIBE"),
        "métodos: {:?}",
        tap.methods
    );
    assert!(
        tap.methods.iter().all(|m| m != "SETUP" && m != "PLAY"),
        "métodos: {:?}",
        tap.methods
    );
}

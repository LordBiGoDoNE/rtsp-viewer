//! Abertura RTSP em duas etapas: conexão, `DESCRIBE` e `SETUP` primeiro, com
//! `initial_pause`; o `PLAY` vem depois, pedido pelo player. Separar as etapas
//! diz ao player em que fase uma falha aconteceu, o que decide a reserva UDP
//! (design D3 da compat-yoosee), e faz o prazo sem pacotes contar do `PLAY`.
//!
//! O `ffmpeg-next` só abre a entrada já tocando e analisando os streams; este
//! módulo usa a API C, como `hw`. O `unsafe` do crate fica nesses dois
//! módulos.
#![allow(unsafe_code)]

use std::ffi::CString;
use std::ptr;

use ff::ffi::{
    AVFormatContext, AVMediaType, AVSTREAM_EVENT_FLAG_NEW_PACKETS, avformat_alloc_context,
    avformat_find_stream_info, avformat_open_input,
};
use ff::format::context::Input;
use ffmpeg_next as ff;

/// Visão, de dentro do callback de interrupção, da entrada que o FFmpeg está
/// lendo. Só existe durante uma chamada do callback.
pub(crate) struct Watch(*const AVFormatContext);

impl Watch {
    /// Verdadeiro quando algum stream de vídeo já recebeu pacote da rede
    /// depois da abertura, inclusive durante `find_stream_info`, que demora
    /// com câmeras de poucos quadros por segundo. Usa o
    /// `AVSTREAM_EVENT_FLAG_NEW_PACKETS`, que o FFmpeg liga ao ler um pacote.
    pub(crate) fn video_packets_arrived(&self) -> bool {
        // SAFETY: o FFmpeg só chama o callback de interrupção de dentro de
        // funções que recebem o contexto vivo, na mesma thread, e `Watch` não
        // sai da chamada do callback. Streams e parâmetros ficam alocados
        // enquanto o contexto existir.
        unsafe {
            let ctx = &*self.0;
            if ctx.streams.is_null() {
                return false;
            }
            (0..ctx.nb_streams as usize).any(|i| {
                let st = &**ctx.streams.add(i);
                !st.codecpar.is_null()
                    && (*st.codecpar).codec_type == AVMediaType::AVMEDIA_TYPE_VIDEO
                    && st.event_flags & AVSTREAM_EVENT_FLAG_NEW_PACKETS != 0
            })
        }
    }
}

/// Ponteiro do contexto levado para dentro do callback, que precisa ser
/// `Send`. O callback roda na thread que chama o FFmpeg com a entrada.
struct Context(*const AVFormatContext);

// SAFETY: o ponteiro só é lido dentro do callback, enquanto o FFmpeg usa o
// contexto (veja `Watch::video_packets_arrived`).
unsafe impl Send for Context {}

/// Conecta e faz `DESCRIBE` e `SETUP`, sem `PLAY`. As opções devem incluir
/// `initial_pause=1` (veja `player::open_options`). `interrupt` é consultado
/// pelo FFmpeg durante toda a vida da entrada e recebe um `Watch` dela.
pub(crate) fn open_paused<F>(
    url: &str,
    mut interrupt: F,
    options: ff::Dictionary,
) -> Result<Input, ff::Error>
where
    F: FnMut(&Watch) -> bool + Send + 'static,
{
    let url = CString::new(url).map_err(|_| ff::Error::InvalidData)?;
    // SAFETY: mesma sequência de `ffmpeg_next::format::input_with_interrupt_
    // and_dictionary`, sem `avformat_find_stream_info`. O contexto alocado é
    // liberado pelo `avformat_open_input` quando ele falha, e pelo `Input`
    // (que guarda o callback de interrupção) quando ele dá certo; com o
    // contexto pré-alocado, o `avformat_open_input` mantém o mesmo ponteiro.
    unsafe {
        let mut ps = avformat_alloc_context();
        if ps.is_null() {
            return Err(ff::Error::Bug);
        }
        let ctx = Context(ps);
        let interrupt = ff::util::interrupt::new(Box::new(move || {
            let ctx = &ctx;
            interrupt(&Watch(ctx.0))
        }));
        (*ps).interrupt_callback = interrupt.interrupt;
        let mut opts = options.disown();
        let res = avformat_open_input(&mut ps, url.as_ptr(), ptr::null(), &mut opts);
        ff::Dictionary::own(opts);
        if res < 0 {
            return Err(ff::Error::from(res));
        }
        // Pacotes contam só depois da abertura: com `initial_pause` não deve
        // haver nenhum, mas o sinal começa limpo de qualquer forma.
        for i in 0..(*ps).nb_streams as usize {
            (**(*ps).streams.add(i)).event_flags &= !AVSTREAM_EVENT_FLAG_NEW_PACKETS;
        }
        Ok(Input::wrap_with_interrupt(ps, interrupt.guard))
    }
}

/// Lê os primeiros pacotes para completar os parâmetros dos streams, como o
/// `ffmpeg_next::format::input` faz depois de abrir. Chamar depois do `PLAY`.
pub(crate) fn find_stream_info(input: &mut Input) -> Result<(), ff::Error> {
    // SAFETY: o ponteiro vem de um `Input` aberto e vivo durante a chamada.
    let res = unsafe { avformat_find_stream_info(input.as_mut_ptr(), ptr::null_mut()) };
    if res < 0 {
        Err(ff::Error::from(res))
    } else {
        Ok(())
    }
}

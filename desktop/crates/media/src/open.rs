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

use ff::ffi::{avformat_alloc_context, avformat_find_stream_info, avformat_open_input};
use ff::format::context::Input;
use ffmpeg_next as ff;

/// Conecta e faz `DESCRIBE` e `SETUP`, sem `PLAY`. As opções devem incluir
/// `initial_pause=1` (veja `player::open_options`). `interrupt` é consultado
/// pelo FFmpeg durante toda a vida da entrada.
pub(crate) fn open_paused<F>(
    url: &str,
    interrupt: F,
    options: ff::Dictionary,
) -> Result<Input, ff::Error>
where
    F: FnMut() -> bool + Send + 'static,
{
    let url = CString::new(url).map_err(|_| ff::Error::InvalidData)?;
    // SAFETY: mesma sequência de `ffmpeg_next::format::input_with_interrupt_
    // and_dictionary`, sem `avformat_find_stream_info`. O contexto alocado é
    // liberado pelo `avformat_open_input` quando ele falha, e pelo `Input`
    // (que guarda o callback de interrupção) quando ele dá certo.
    unsafe {
        let mut ps = avformat_alloc_context();
        if ps.is_null() {
            return Err(ff::Error::Bug);
        }
        let interrupt = ff::util::interrupt::new(Box::new(interrupt));
        (*ps).interrupt_callback = interrupt.interrupt;
        let mut opts = options.disown();
        let res = avformat_open_input(&mut ps, url.as_ptr(), ptr::null(), &mut opts);
        ff::Dictionary::own(opts);
        if res < 0 {
            return Err(ff::Error::from(res));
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

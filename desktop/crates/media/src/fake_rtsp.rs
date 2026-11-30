//! Servidor RTSP mínimo para os testes da reserva UDP do player. Imita o que
//! o MediaMTX não imita: aceitar o `PLAY` por TCP e não mandar nada, mandar
//! pacotes devagar, ou fechar a conexão no `SETUP`.
#![cfg(test)]

use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

/// O que o servidor falso faz quando o `SETUP` pede TCP. O `SETUP` por UDP
/// sempre recebe 461.
#[derive(Clone, Copy)]
pub(crate) enum TcpSetup {
    /// Aceita, responde ao `PLAY` e não manda nenhum pacote.
    AcceptSilent,
    /// Aceita e, depois do `PLAY`, manda um pacote RTP intercalado de vídeo a
    /// cada `SLOW_PACKET_INTERVAL`, como uma câmera de poucos quadros por
    /// segundo sem taxa de quadros no SDP nem no SPS: a análise dos streams
    /// do FFmpeg passa dos 5 s com pacotes chegando.
    AcceptSlow,
    /// Fecha a conexão.
    Close,
}

/// Intervalo entre os pacotes do modo `AcceptSlow`.
pub(crate) const SLOW_PACKET_INTERVAL: Duration = Duration::from_millis(200);

/// Manda, até a conexão cair, quadros H.264 de uma fatia não IDR (conteúdo
/// fictício, que o decodificador descarta), um por pacote RTP intercalado no
/// canal 0, com o relógio de 90 kHz andando no ritmo do envio. A trava evita
/// misturar um pacote com uma resposta RTSP na mesma conexão.
fn send_slow_video(out: &Mutex<TcpStream>) {
    let step = u32::try_from(SLOW_PACKET_INTERVAL.as_millis() * 90).unwrap();
    for seq in 0u16.. {
        let timestamp = u32::from(seq).wrapping_mul(step);
        let mut rtp = vec![0x80, 0xE0];
        rtp.extend_from_slice(&seq.to_be_bytes());
        rtp.extend_from_slice(&timestamp.to_be_bytes());
        rtp.extend_from_slice(&0x1234_5678u32.to_be_bytes());
        // NAL tipo 1; `first_mb_in_slice` = 0 abre um quadro novo.
        rtp.extend_from_slice(&[0x41, 0x9A, 0x00, 0x11, 0x22, 0x33]);
        let mut frame = vec![b'$', 0];
        frame.extend_from_slice(&u16::try_from(rtp.len()).unwrap().to_be_bytes());
        frame.extend_from_slice(&rtp);
        if out.lock().unwrap().write_all(&frame).is_err() {
            return;
        }
        thread::sleep(SLOW_PACKET_INTERVAL);
    }
}

/// Servidor RTSP mínimo em `127.0.0.1`; devolve a URL e os métodos
/// recebidos, em ordem, com o transporte pedido no `SETUP`.
pub(crate) fn fake_rtsp(tcp_setup: TcpSetup) -> (String, Arc<Mutex<Vec<String>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("rtsp://{}/x", listener.local_addr().unwrap());
    let log = Arc::new(Mutex::new(vec![]));
    let server_log = log.clone();
    let base = url.clone();
    thread::spawn(move || {
        for conn in listener.incoming() {
            let Ok(conn) = conn else { return };
            let log = server_log.clone();
            let base = base.clone();
            thread::spawn(move || {
                let out = Arc::new(Mutex::new(conn.try_clone().unwrap()));
                let mut reader = BufReader::new(conn);
                loop {
                    let mut head = vec![];
                    loop {
                        let mut line = String::new();
                        match reader.read_line(&mut line) {
                            Ok(0) | Err(_) => return,
                            Ok(_) if line == "\r\n" => break,
                            Ok(_) => head.push(line.trim_end().to_string()),
                        }
                    }
                    let method = head[0].split(' ').next().unwrap_or("").to_string();
                    let header = |name: &str| {
                        head.iter()
                            .find_map(|h| h.strip_prefix(name).map(str::trim))
                            .unwrap_or("")
                            .to_string()
                    };
                    let cseq = header("CSeq:");
                    let transport = header("Transport:");
                    let tcp = transport.contains("TCP");
                    log.lock().unwrap().push(match method.as_str() {
                        "SETUP" if tcp => "SETUP tcp".to_string(),
                        "SETUP" => "SETUP udp".to_string(),
                        m => m.to_string(),
                    });
                    let reply = match method.as_str() {
                        "OPTIONS" => format!(
                            "RTSP/1.0 200 OK\r\nCSeq: {cseq}\r\nPublic: OPTIONS, DESCRIBE, SETUP, PLAY, TEARDOWN\r\n\r\n"
                        ),
                        "DESCRIBE" => {
                            let sdp = "v=0\r\no=- 0 0 IN IP4 127.0.0.1\r\ns=falsa\r\nc=IN IP4 0.0.0.0\r\nt=0 0\r\nm=video 0 RTP/AVP 96\r\na=rtpmap:96 H264/90000\r\na=control:trackID=0\r\n";
                            format!(
                                "RTSP/1.0 200 OK\r\nCSeq: {cseq}\r\nContent-Base: {base}/\r\nContent-Type: application/sdp\r\nContent-Length: {}\r\n\r\n{sdp}",
                                sdp.len()
                            )
                        }
                        "SETUP" if tcp => match tcp_setup {
                            TcpSetup::Close => return,
                            TcpSetup::AcceptSilent | TcpSetup::AcceptSlow => format!(
                                "RTSP/1.0 200 OK\r\nCSeq: {cseq}\r\nTransport: RTP/AVP/TCP;unicast;interleaved=0-1\r\nSession: 1234\r\n\r\n"
                            ),
                        },
                        "SETUP" => {
                            format!("RTSP/1.0 461 Unsupported Transport\r\nCSeq: {cseq}\r\n\r\n")
                        }
                        _ => {
                            format!("RTSP/1.0 200 OK\r\nCSeq: {cseq}\r\nSession: 1234\r\n\r\n")
                        }
                    };
                    if out.lock().unwrap().write_all(reply.as_bytes()).is_err() {
                        return;
                    }
                    if method == "PLAY" && matches!(tcp_setup, TcpSetup::AcceptSlow) {
                        let video = out.clone();
                        thread::spawn(move || send_slow_video(&video));
                    }
                }
            });
        }
    });
    (url, log)
}

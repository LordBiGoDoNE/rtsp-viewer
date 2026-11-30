package rtspviewer.app.player

import androidx.annotation.OptIn
import androidx.media3.common.C
import androidx.media3.common.PlaybackException
import androidx.media3.common.Tracks
import androidx.media3.common.util.UnstableApi
import androidx.media3.exoplayer.ExoPlaybackException
import androidx.media3.exoplayer.rtsp.RtspMediaSource
import java.io.EOFException
import java.net.ConnectException
import java.net.NoRouteToHostException
import java.net.SocketException
import java.net.SocketTimeoutException
import java.net.UnknownHostException
import rtspviewer.core.application.StreamError
import rtspviewer.core.domain.redactCredentials

/** Nome curto do codec a partir do MIME (`video/avc` → `h264`). */
fun codecName(mime: String?): String = when (mime) {
    null -> "desconhecido"
    "video/avc" -> "h264"
    "video/hevc" -> "hevc"
    "video/mjpeg", "video/x-motion-jpeg" -> "mjpeg"
    "video/mp4v-es" -> "mpeg4"
    "video/x-vnd.on2.vp8" -> "vp8"
    "video/x-vnd.on2.vp9" -> "vp9"
    "video/av01" -> "av1"
    else -> mime.substringAfter('/')
}

/**
 * Traduz um erro do Media3 para as falhas da spec. A mensagem passa por
 * [redactCredentials]: nada de usuário ou senha em tela ou log.
 */
@OptIn(UnstableApi::class)
fun mapPlaybackError(e: PlaybackException): StreamError {
    if (causes(e).any { it is RtspMediaSource.RtspPlaybackException && AUTH_FAILED.containsMatchIn(it.message.orEmpty()) }) {
        return StreamError.AuthenticationFailed()
    }
    // A câmera respondeu, mas nenhuma trilha tem depacketizador no Media3
    // (MJPEG, por exemplo): o codec não chega até aqui e reconectar não adianta.
    if (causes(e).any { it.message == NO_PLAYABLE_TRACK }) {
        return StreamError.UnsupportedCodec(codecName(null))
    }
    val detail = redactCredentials(causes(e).mapNotNull { it.message }.lastOrNull() ?: e.errorCodeName)
    return when (e.errorCode) {
        PlaybackException.ERROR_CODE_DECODER_INIT_FAILED,
        PlaybackException.ERROR_CODE_DECODER_QUERY_FAILED,
        PlaybackException.ERROR_CODE_DECODING_FORMAT_UNSUPPORTED,
        PlaybackException.ERROR_CODE_DECODING_FORMAT_EXCEEDS_CAPABILITIES,
        -> StreamError.UnsupportedCodec(codecName((e as? ExoPlaybackException)?.rendererFormat?.sampleMimeType))

        PlaybackException.ERROR_CODE_IO_NETWORK_CONNECTION_FAILED,
        PlaybackException.ERROR_CODE_IO_NETWORK_CONNECTION_TIMEOUT,
        PlaybackException.ERROR_CODE_IO_UNSPECIFIED,
        PlaybackException.ERROR_CODE_TIMEOUT,
        PlaybackException.ERROR_CODE_IO_BAD_HTTP_STATUS,
        PlaybackException.ERROR_CODE_IO_FILE_NOT_FOUND,
        -> StreamError.Unreachable(detail)

        else -> StreamError.Other(detail)
    }
}

/**
 * Falha das trilhas: sem trilha de vídeo, [StreamError.NoVideo]; com vídeo e
 * nenhum decoder para ele, [StreamError.UnsupportedCodec]; senão `null`.
 *
 * Limite do Media3 1.11: o `RtspClient` descarta do SDP as trilhas sem
 * depacketizador (MJPEG e outros fora de `RtpPayloadFormat.isFormatSupported`).
 * Se só sobrar áudio, o vídeo some antes de chegar aqui e o resultado é
 * [StreamError.NoVideo]; se não sobrar nada, é o "No playable track." tratado
 * em [mapPlaybackError].
 */
@OptIn(UnstableApi::class)
fun tracksFailure(tracks: Tracks): StreamError? {
    if (tracks.isEmpty) return null
    val video = tracks.groups.filter { it.type == C.TRACK_TYPE_VIDEO }
    return when {
        video.isEmpty() -> StreamError.NoVideo()
        video.none { it.isSupported } -> StreamError.UnsupportedCodec(codecName(video.first().getTrackFormat(0).sampleMimeType))
        else -> null
    }
}

/**
 * A falha pode ser do transporte e vale tentar o outro, uma vez (design D4 da
 * `compat-yoosee`)? O controlador só pergunta antes de chegar dado de vídeo.
 * A spec chama a decisão de `shouldTryUdp`; ela vale também para voltar ao TCP
 * quando o transporte lembrado era UDP.
 *
 * - Sim: status RTSP no `SETUP` que não seja 401, 403 ou 404, como 461
 *   "Unsupported Transport", ou a conexão fechada pela câmera depois de
 *   aceitar (fim do stream, conexão derrubada).
 * - Não: autenticação, caminho inexistente, sem vídeo, codec não suportado e
 *   falha ao conectar (porta fechada, câmera desligada, prazo do `connect`). O
 *   RTSP usa TCP nos dois transportes: sem conexão, o UDP não ajuda.
 */
@OptIn(UnstableApi::class)
fun shouldTryUdp(e: PlaybackException): Boolean {
    when (mapPlaybackError(e)) {
        is StreamError.AuthenticationFailed, is StreamError.UnsupportedCodec, is StreamError.NoVideo -> return false
        else -> Unit
    }
    val chain = causes(e).toList()
    val status = chain.firstNotNullOfOrNull { c ->
        (c as? RtspMediaSource.RtspPlaybackException)?.message?.let(RTSP_STATUS::find)
    }
    if (status != null) {
        val (method, code) = status.destructured
        return method == "SETUP" && code.toInt() !in NOT_TRANSPORT_STATUS
    }
    if (chain.any { it is ConnectException || it is NoRouteToHostException || it is UnknownHostException || it is SocketTimeoutException }) {
        return false
    }
    return chain.any { it is EOFException || it is SocketException }
}

/** `SETUP 461`, `DESCRIBE 404`… (mensagem do `RtspClient` do Media3 1.11). */
private val RTSP_STATUS = Regex("""\b([A-Z_]+) (\d{3})\b""")

/** Status que não dependem do transporte: autenticação e caminho. */
private val NOT_TRANSPORT_STATUS = setOf(401, 403, 404)

/** `DESCRIBE 401`, `SETUP 401`… (RtspClient do Media3 1.11). */
private val AUTH_FAILED = Regex("""\b401\b""")

/** Mensagem do `RtspClient` (Media3 1.11) quando nenhuma trilha do SDP é reproduzível. */
private const val NO_PLAYABLE_TRACK = "No playable track."

private fun causes(e: Throwable): Sequence<Throwable> = generateSequence(e) { it.cause.takeIf { c -> c !== it } }.take(10)

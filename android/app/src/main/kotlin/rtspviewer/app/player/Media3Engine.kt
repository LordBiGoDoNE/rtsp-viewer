package rtspviewer.app.player

import android.content.Context
import android.media.MediaCodecList
import android.net.TrafficStats
import android.os.Build
import android.os.Handler
import android.os.Looper
import android.os.Process
import android.os.SystemClock
import android.view.Surface
import android.view.SurfaceView
import androidx.annotation.OptIn
import androidx.media3.common.Format
import androidx.media3.common.MediaItem
import androidx.media3.common.PlaybackException
import androidx.media3.common.Player
import androidx.media3.common.Timeline
import androidx.media3.common.Tracks
import androidx.media3.common.util.UnstableApi
import androidx.media3.exoplayer.DecoderReuseEvaluation
import androidx.media3.exoplayer.DefaultLoadControl
import androidx.media3.exoplayer.DefaultRenderersFactory
import androidx.media3.exoplayer.ExoPlayer
import androidx.media3.exoplayer.analytics.AnalyticsListener
import androidx.media3.exoplayer.rtsp.RtspMediaSource
import rtspviewer.core.application.StreamError
import rtspviewer.core.domain.ConnectionUrl

/**
 * Motor de vídeo com Media3/ExoPlayer (design D3): RTSP com RTP por TCP ou,
 * na reserva, por UDP (design D4 da `compat-yoosee`), buffers pequenos para
 * baixa latência, `MediaCodec` por hardware com fallback para software e
 * vídeo direto numa `SurfaceView`. Usar só na thread principal.
 *
 * [rxBytes] conta os bytes recebidos pelo app (padrão: `TrafficStats` do
 * próprio UID). Serve para saber se chegam dados depois da conexão, nos dois
 * transportes, mesmo antes do primeiro quadro-chave: o Media3 descarta as
 * amostras até ele, então o buffer não serve de sinal com GOP longo.
 *
 * Transporte efetivo: na tentativa UDP, o Media3 1.11 volta sozinho ao TCP
 * (461 no `SETUP` por UDP, ou nenhum pacote UDP no prazo dele). A volta abre
 * uma segunda conexão RTSP ([RtspSockets]); o motor avisa
 * [VideoEngine.Listener.onTransport] e o [StreamInfo] passa a dizer TCP.
 */
@OptIn(UnstableApi::class)
class Media3Engine(
    private val context: Context,
    private val rxBytes: () -> Long = { TrafficStats.getUidRxBytes(Process.myUid()) },
) : VideoEngine {
    private var player: ExoPlayer? = null
    private var sockets: RtspSockets? = null
    private var dataWatch: DataWatch? = null
    private var surfaceView: SurfaceView? = null
    private var surface: Surface? = null
    private val main = Handler(Looper.getMainLooper())

    /** Marca da tentativa atual; avisos de tentativas antigas são ignorados. */
    private var attempt: Any? = null

    /** Onde o vídeo é desenhado; pode mudar com a tela aberta (rotação, tela cheia). */
    fun setSurfaceView(view: SurfaceView?) {
        surfaceView = view
        surface = null
        player?.let { p -> if (view != null) p.setVideoSurfaceView(view) else p.clearVideoSurface() }
    }

    /** Alternativa à [SurfaceView] (testes). */
    fun setSurface(target: Surface?) {
        surface = target
        surfaceView = null
        player?.setVideoSurface(target)
    }

    /** Ver [DATA_SIGNAL_DELAY_MS]. */
    override val dataSignalDelayMs: Long = DATA_SIGNAL_DELAY_MS

    override fun open(url: ConnectionUrl, transport: Transport, listener: VideoEngine.Listener) {
        close()
        val token = Any()
        val decoderEvents = DecoderEvents(listener, transport)
        val watch = DataWatch(rxBytes, listener)
        val net = RtspSockets(TIMEOUT_MS.toInt()) { count ->
            if (transport == Transport.Udp && count == 2) {
                main.post {
                    if (attempt !== token) return@post
                    // Conexão nova: a vigia de dados recomeça daqui.
                    watch.restart()
                    listener.onTransport(Transport.Tcp)
                    decoderEvents.useTransport(Transport.Tcp)
                }
            }
        }
        val p = ExoPlayer.Builder(context, renderersFactory())
            .setLoadControl(loadControl())
            .setReleaseTimeoutMs(RELEASE_TIMEOUT_MS)
            .build()
        surfaceView?.let(p::setVideoSurfaceView) ?: surface?.let(p::setVideoSurface)
        p.addListener(PlayerEvents(p, listener, watch))
        p.addAnalyticsListener(decoderEvents)
        // Sem `force`, o Media3 começa pelo UDP e pode voltar sozinho ao TCP
        // (461 ou prazo dele); a volta é detectada pela segunda conexão (D4).
        val source = RtspMediaSource.Factory()
            .setForceUseRtpTcp(transport == Transport.Tcp)
            .setTimeoutMs(TIMEOUT_MS)
            .setSocketFactory(net)
            .createMediaSource(MediaItem.fromUri(url.expose()))
        p.setMediaSource(source)
        p.playWhenReady = true
        p.prepare()
        player = p
        sockets = net
        dataWatch = watch
        attempt = token
    }

    /**
     * Libera o player em até [RELEASE_TIMEOUT_MS] (spec `live-view`: conexão
     * encerrada em até 1 s, inclusive com a câmera sem responder). Conexões
     * ainda pendentes são abortadas antes, para a thread de reprodução não
     * ficar presa no `connect`; as que sobrarem são fechadas depois.
     */
    override fun close() {
        val p = player ?: return
        val net = sockets
        attempt = null
        player = null
        sockets = null
        dataWatch?.stop()
        dataWatch = null
        net?.abortPending()
        p.release()
        net?.closeAll()
    }

    private fun renderersFactory() = AppRenderersFactory(context)
        .setEnableDecoderFallback(true)
        .setExtensionRendererMode(DefaultRenderersFactory.EXTENSION_RENDERER_MODE_OFF)

    private fun loadControl() = DefaultLoadControl.Builder()
        .setBufferDurationsMs(MIN_BUFFER_MS, MAX_BUFFER_MS, PLAYBACK_BUFFER_MS, REBUFFER_MS)
        .setPrioritizeTimeOverSizeThresholds(true)
        .build()

    private class PlayerEvents(
        private val player: ExoPlayer,
        private val listener: VideoEngine.Listener,
        private val watch: DataWatch,
    ) : Player.Listener {
        private var failed = false

        override fun onIsPlayingChanged(isPlaying: Boolean) {
            if (isPlaying && !failed) {
                watch.stop()
                listener.onPlaying()
            }
        }

        /**
         * A timeline da sessão chega com a resposta ao `DESCRIBE`. Antes, no
         * `prepare`, o `RtspMediaSource` (1.11) publica uma timeline
         * provisória (`Window.isPlaceholder`), ainda sem conexão: essa não conta.
         */
        override fun onTimelineChanged(timeline: Timeline, reason: Int) {
            if (failed || reason != Player.TIMELINE_CHANGE_REASON_SOURCE_UPDATE || timeline.isEmpty) return
            if (timeline.getWindow(0, Timeline.Window()).isPlaceholder) return
            if (watch.start()) listener.onConnected()
        }

        override fun onPlaybackStateChanged(playbackState: Int) {
            // Stream ao vivo que "termina" é queda da câmera.
            if (playbackState == Player.STATE_ENDED) fail(StreamError.Unreachable("a câmera encerrou o stream"))
        }

        override fun onPlayerError(error: PlaybackException) {
            fail(mapPlaybackError(error), shouldTryUdp(error))
        }

        override fun onTracksChanged(tracks: Tracks) {
            tracksFailure(tracks)?.let(::fail)
        }

        private fun fail(error: StreamError, transportSuspect: Boolean = false) {
            if (failed) return
            failed = true
            watch.stop()
            player.playWhenReady = false
            listener.onFailure(error, transportSuspect)
        }
    }

    private class DecoderEvents(
        private val listener: VideoEngine.Listener,
        /** Transporte efetivo; muda para TCP se o Media3 voltar sozinho ao TCP. */
        private var transport: Transport,
    ) : AnalyticsListener {
        private var decoder: String? = null
        private var format: Format? = null

        /** O decoder pode ter subido com o formato do SDP antes da volta: republica. */
        fun useTransport(effective: Transport) {
            transport = effective
            publish()
        }

        override fun onVideoDecoderInitialized(
            eventTime: AnalyticsListener.EventTime,
            decoderName: String,
            initializedTimestampMs: Long,
            initializationDurationMs: Long,
        ) {
            decoder = decoderName
            publish()
        }

        override fun onVideoInputFormatChanged(
            eventTime: AnalyticsListener.EventTime,
            format: Format,
            decoderReuseEvaluation: DecoderReuseEvaluation?,
        ) {
            this.format = format
            publish()
        }

        private fun publish() {
            val name = decoder ?: return
            val f = format ?: return
            listener.onInfo(StreamInfo(codecName(f.sampleMimeType), f.width, f.height, name, isHardware(name), transport))
        }
    }

    /**
     * Depois da conexão, lê o contador a cada [DATA_POLL_MS] e avisa
     * [VideoEngine.Listener.onData] uma vez, quando o [DataSignal] disser que
     * os dados vêm chegando (não só a sobra da sessão anterior). Sem contagem no aparelho
     * (`TrafficStats` sem suporte), avisa na hora, e a espera de dados do
     * controlador não age.
     */
    private class DataWatch(private val rxBytes: () -> Long, private val listener: VideoEngine.Listener) {
        private val handler = Handler(Looper.getMainLooper())
        private var signal = DataSignal()
        private var startedAt = 0L
        private var watching = false
        private var done = false

        /** Começa a vigiar; devolve `false` se já começou ou acabou. */
        fun start(): Boolean {
            if (watching || done) return false
            val now = rxBytes()
            if (now < 0) {
                done = true
                handler.post { listener.onData() }
                return true
            }
            startedAt = SystemClock.elapsedRealtime()
            signal.reading(now, 0)
            watching = true
            handler.postDelayed(::check, DATA_POLL_MS)
            return true
        }

        /** O Media3 abriu outra conexão (volta ao TCP): nova linha de base, se ainda vigiando. */
        fun restart() {
            if (!watching) return
            signal = DataSignal()
            startedAt = SystemClock.elapsedRealtime()
            signal.reading(rxBytes(), 0)
        }

        private fun check() {
            if (!watching) return
            if (signal.reading(rxBytes(), SystemClock.elapsedRealtime() - startedAt)) {
                stop()
                listener.onData()
            } else {
                handler.postDelayed(::check, DATA_POLL_MS)
            }
        }

        fun stop() {
            watching = false
            done = true
            handler.removeCallbacksAndMessages(null)
        }
    }

    companion object {
        const val DATA_POLL_MS = 200L

        /**
         * Defasagem do sinal de dados: cache do `TrafficStats` (~1 s), o tempo
         * de juntar 4 KB a 256 kbit/s (~130 ms) e uma leitura (200 ms), com folga.
         */
        const val DATA_SIGNAL_DELAY_MS = 1_500L

        // Buffers pequenos: a imagem aparece logo e a latência fica baixa (D3).
        const val MIN_BUFFER_MS = 250
        const val MAX_BUFFER_MS = 1_000
        const val PLAYBACK_BUFFER_MS = 100
        const val REBUFFER_MS = 250
        const val TIMEOUT_MS = 5_000L

        /** Espera máxima do `release()` na thread principal (o padrão do Media3 é 500 ms). */
        const val RELEASE_TIMEOUT_MS = 300L

        /** Decoder por hardware? API 29+ pergunta ao sistema; antes, pelo nome. */
        fun isHardware(decoderName: String): Boolean {
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
                MediaCodecList(MediaCodecList.ALL_CODECS).codecInfos
                    .firstOrNull { it.name == decoderName }
                    ?.let { return it.isHardwareAccelerated }
            }
            val n = decoderName.lowercase()
            return !(n.startsWith("omx.google.") || n.startsWith("c2.android.") || n.contains(".sw."))
        }
    }
}

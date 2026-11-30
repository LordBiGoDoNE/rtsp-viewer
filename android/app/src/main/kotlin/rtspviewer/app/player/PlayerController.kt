package rtspviewer.app.player

import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Job
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.launch
import rtspviewer.core.application.StreamError
import rtspviewer.core.application.StreamRequest
import rtspviewer.core.domain.ConnectionUrl
import rtspviewer.core.domain.ReconnectPolicy

/** Estados visíveis da reprodução (spec `live-view`, "Estados e reconexão"). */
sealed interface PlayerState {
    data object Idle : PlayerState
    data object Connecting : PlayerState
    data object Playing : PlayerState
    data class Reconnecting(val attempt: Int, val delayMs: Long) : PlayerState
    data class Failed(val error: StreamError) : PlayerState
}

/** Informações do painel "Informações". */
data class StreamInfo(
    val codec: String,
    val width: Int,
    val height: Int,
    /** Nome do decoder (`MediaCodec`). */
    val decoder: String,
    val hardware: Boolean,
    /** Transporte efetivo do RTP da tentativa que está tocando (não só o pedido). */
    val transport: Transport = Transport.Tcp,
) {
    /** "hardware (c2.qti.avc.decoder)" ou "software (c2.android.avc.decoder)". */
    val decodeLabel: String get() = "${if (hardware) "hardware" else "software"} ($decoder)"
}

/**
 * Motor de vídeo (Media3 no app, falso nos testes). Todos os métodos e
 * callbacks acontecem na thread principal.
 */
interface VideoEngine {
    /** Abre a câmera com RTP por [transport]. */
    fun open(url: ConnectionUrl, transport: Transport, listener: Listener)

    /** Encerra a conexão e libera o decoder. Idempotente. */
    fun close()

    /**
     * Quanto o aviso [Listener.onData] pode chegar depois dos dados (o
     * contador de bytes do Android vem de um cache). O controlador espera isso
     * além dos 5 s antes de decidir que não chegou nada.
     */
    val dataSignalDelayMs: Long get() = 0

    interface Listener {
        /** A câmera respondeu ao `DESCRIBE`: a conexão RTSP está de pé. */
        fun onConnected() {}

        /** Chegaram dados da câmera depois da conexão, antes mesmo do primeiro quadro. */
        fun onData() {}

        /**
         * O RTP passou a usar [transport] dentro da mesma tentativa: o Media3
         * voltou sozinho do UDP para o TCP (design D4).
         */
        fun onTransport(transport: Transport) {}

        fun onPlaying()

        fun onInfo(info: StreamInfo)

        /**
         * A tentativa falhou. [transportSuspect]: a falha pode ser do
         * transporte ([shouldTryUdp]).
         */
        fun onFailure(error: StreamError, transportSuspect: Boolean = false)
    }
}

/**
 * Máquina de estados da reprodução, independente do Media3: conectando,
 * reproduzindo, reconectando com espera crescente (1–30 s, reinício após 10 s
 * estáveis) e erro. Falhas que exigem ação do usuário (senha, codec) param sem
 * reconectar. Chamar só na thread principal; [scope] usa o dispatcher dela.
 *
 * Reserva UDP (design D4 da `compat-yoosee`): cada abertura começa pelo
 * transporte lembrado para a câmera em [transports], ou por TCP. Se a
 * tentativa falhar por transporte antes de chegar dado ([shouldTryUdp]), ou
 * se nenhum dado chegar em [NO_DATA_TIMEOUT_MS] depois da conexão (mais a
 * defasagem do sinal, [VideoEngine.dataSignalDelayMs]), a mesma
 * abertura tenta o outro transporte uma vez, sem esperar. O transporte que
 * deu o primeiro quadro fica lembrado: o efetivo, não o pedido. Se o Media3
 * voltar sozinho do UDP para o TCP ([VideoEngine.Listener.onTransport]), a
 * abertura já tentou os dois e a troca conta como feita.
 *
 * Primeiro quadro: com o decoder já pronto ([VideoEngine.Listener.onInfo]) e
 * nenhum quadro em [FIRST_FRAME_TIMEOUT_MS], a reprodução para com
 * [StreamError.UnsupportedCodec]. É o caso de um stream cujos quadros-chave o
 * Media3 1.11 não reconhece (H.265 só com CRA, sem IDR; design D3): os dados
 * chegam, mas são todos descartados à espera de um quadro-chave, e reconectar
 * não muda isso. Sem esse prazo a tela ficaria em "Conectando" para sempre. O
 * prazo conta a partir da tentativa que conectou: a troca de transporte o
 * reinicia.
 */
class PlayerController(
    private val engine: VideoEngine,
    private val scope: CoroutineScope,
    private val transports: TransportMemory = TransportMemory(),
    private val clock: () -> Long = System::currentTimeMillis,
) {
    private val _state = MutableStateFlow<PlayerState>(PlayerState.Idle)
    val state: StateFlow<PlayerState> = _state.asStateFlow()

    private val _info = MutableStateFlow<StreamInfo?>(null)
    val info: StateFlow<StreamInfo?> = _info.asStateFlow()

    private var request: StreamRequest? = null
    private var policy = ReconnectPolicy()
    private var session = 0L
    private var retryJob: Job? = null
    private var firstFrameJob: Job? = null
    private var dataJob: Job? = null
    private var playingSince: Long? = null

    /** Transporte pedido na tentativa atual. */
    private var transport = Transport.Tcp

    /** Transporte efetivo da tentativa atual (o Media3 pode voltar sozinho ao TCP). */
    private var effective = Transport.Tcp

    /** Esta abertura já trocou de transporte (a troca acontece uma vez). */
    private var switched = false

    /** Chegou dado da câmera nesta tentativa. */
    private var dataSeen = false

    /** Abre a câmera; substitui qualquer reprodução anterior. */
    fun start(request: StreamRequest) {
        stop()
        this.request = request
        policy = ReconnectPolicy()
        _state.value = PlayerState.Connecting
        openFresh()
    }

    /** "Tentar de novo" depois de um erro, com a sequência de esperas zerada. */
    fun retry() {
        request?.let(::start)
    }

    /** Encerra a conexão (sair da tela, app em segundo plano). */
    fun stop() {
        session++
        retryJob?.cancel()
        retryJob = null
        cancelWaits()
        playingSince = null
        engine.close()
        request = null
        _info.value = null
        _state.value = PlayerState.Idle
    }

    /** Nova abertura: começa pelo transporte lembrado, com direito a uma troca. */
    private fun openFresh() {
        val req = request ?: return
        switched = false
        open(transports[req.displayUrl] ?: Transport.Tcp)
    }

    private fun open(transport: Transport) {
        val req = request ?: return
        val mySession = ++session
        this.transport = transport
        effective = transport
        playingSince = null
        dataSeen = false
        engine.open(
            req.url,
            transport,
            object : VideoEngine.Listener {
                override fun onConnected() {
                    if (mySession != session || dataSeen || dataJob != null) return
                    waitForData(mySession)
                }

                override fun onData() {
                    if (mySession != session) return
                    dataArrived()
                }

                override fun onTransport(transport: Transport) {
                    if (mySession != session || transport == effective) return
                    effective = transport
                    switched = true
                    // Conexão nova do Media3: a espera recomeça. Sem isso, a
                    // volta ao TCP depois do prazo UDP dele (5 s) quase não
                    // teria tempo de mostrar dados.
                    if (!dataSeen && dataJob != null) {
                        dataJob?.cancel()
                        waitForData(mySession)
                    }
                }

                override fun onPlaying() {
                    if (mySession != session) return
                    dataArrived()
                    cancelFirstFrameWait()
                    if (playingSince == null) {
                        playingSince = clock()
                        transports.remember(req.displayUrl, effective)
                    }
                    _state.value = PlayerState.Playing
                }

                override fun onInfo(info: StreamInfo) {
                    if (mySession != session) return
                    _info.value = info
                    if (playingSince == null && firstFrameJob == null) {
                        firstFrameJob = scope.launch {
                            delay(FIRST_FRAME_TIMEOUT_MS)
                            firstFrameJob = null
                            if (mySession == session) handleFailure(StreamError.UnsupportedCodec(info.codec))
                        }
                    }
                }

                override fun onFailure(error: StreamError, transportSuspect: Boolean) {
                    if (mySession == session) failed(error, transportSuspect)
                }
            },
        )
    }

    /** Espera dados por [NO_DATA_TIMEOUT_MS], mais a defasagem do sinal do motor. */
    private fun waitForData(mySession: Long) {
        dataJob = scope.launch {
            delay(NO_DATA_TIMEOUT_MS + engine.dataSignalDelayMs)
            dataJob = null
            if (mySession == session && !dataSeen) {
                failed(StreamError.Unreachable("nenhum dado de vídeo em ${NO_DATA_TIMEOUT_MS / 1000} s"), transportSuspect = true)
            }
        }
    }

    private fun dataArrived() {
        dataSeen = true
        dataJob?.cancel()
        dataJob = null
    }

    /** Falha da tentativa atual: troca de transporte, uma vez, ou segue para [handleFailure]. */
    private fun failed(error: StreamError, transportSuspect: Boolean) {
        if (transportSuspect && !dataSeen && !switched) {
            switched = true
            cancelWaits()
            engine.close()
            _info.value = null
            open(transport.other)
            return
        }
        handleFailure(error)
    }

    private fun cancelFirstFrameWait() {
        firstFrameJob?.cancel()
        firstFrameJob = null
    }

    private fun cancelWaits() {
        cancelFirstFrameWait()
        dataJob?.cancel()
        dataJob = null
    }

    private fun handleFailure(error: StreamError) {
        cancelWaits()
        engine.close()
        session++
        _info.value = null // o decoder foi liberado; o painel não mostra dados velhos
        playingSince?.let { policy.recordPlayback(clock() - it) }
        playingSince = null
        if (!error.isRetryable) {
            _state.value = PlayerState.Failed(error)
            return
        }
        val (attempt, delayMs) = policy.nextDelay()
        _state.value = PlayerState.Reconnecting(attempt, delayMs)
        retryJob = scope.launch {
            delay(delayMs)
            retryJob = null
            openFresh()
        }
    }
}

/** Espera máxima pelo primeiro quadro com o decoder pronto; folga sobre intervalos de quadro-chave usuais. */
const val FIRST_FRAME_TIMEOUT_MS = 15_000L

/** Espera máxima por dados depois da conexão; sem eles, a tentativa conta como falha de transporte (D4). */
const val NO_DATA_TIMEOUT_MS = 5_000L

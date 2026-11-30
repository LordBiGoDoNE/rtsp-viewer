package rtspviewer.app.player

import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertIs
import kotlinx.coroutines.ExperimentalCoroutinesApi
import kotlinx.coroutines.test.TestScope
import kotlinx.coroutines.test.advanceTimeBy
import kotlinx.coroutines.test.runCurrent
import kotlinx.coroutines.test.runTest
import rtspviewer.core.application.StreamError
import rtspviewer.core.application.StreamRequest
import rtspviewer.core.domain.CameraId
import rtspviewer.core.domain.RtspUrl

/** Motor falso: registra aberturas e fechamentos e deixa o teste disparar eventos. */
private class FakeEngine : VideoEngine {
    var opens = 0
    val transports = mutableListOf<Transport>()
    var closes = 0
    var listener: VideoEngine.Listener? = null
    val isOpen get() = listener != null
    override var dataSignalDelayMs = 0L

    override fun open(url: rtspviewer.core.domain.ConnectionUrl, transport: Transport, listener: VideoEngine.Listener) {
        opens++
        transports += transport
        this.listener = listener
    }

    override fun close() {
        if (listener != null) closes++
        listener = null
    }
}

@OptIn(ExperimentalCoroutinesApi::class)
class PlayerControllerTest {
    private val request = StreamRequest(
        CameraId.generate(),
        RtspUrl.parse("rtsp://h/s").url.withCredentials("admin", null),
        "rtsp://h/s",
    )

    private fun TestScope.controller(engine: FakeEngine) =
        PlayerController(engine, backgroundScope) { testScheduler.currentTime }

    @Test
    fun conectaEReproduz() = runTest {
        val e = FakeEngine()
        val c = controller(e)
        c.start(request)
        assertEquals(PlayerState.Connecting, c.state.value)
        e.listener!!.onPlaying()
        assertEquals(PlayerState.Playing, c.state.value)
        e.listener!!.onInfo(StreamInfo("h264", 1280, 720, "c2.qti.avc.decoder", true))
        assertEquals("hardware (c2.qti.avc.decoder)", c.info.value!!.decodeLabel)
    }

    @Test
    fun falhaLimpaAsInformacoes() = runTest {
        val e = FakeEngine()
        val c = controller(e)
        c.start(request)
        e.listener!!.onPlaying()
        e.listener!!.onInfo(StreamInfo("h264", 1280, 720, "c2.qti.avc.decoder", true))
        e.listener!!.onFailure(StreamError.Unreachable("x"))
        assertIs<PlayerState.Reconnecting>(c.state.value)
        assertEquals(null, c.info.value)
    }

    @Test
    fun quedaReconectaComEsperaCrescente() = runTest {
        val e = FakeEngine()
        val c = controller(e)
        c.start(request)
        val esperas = mutableListOf<Long>()
        repeat(7) {
            e.listener!!.onFailure(StreamError.Unreachable("tempo"))
            val s = assertIs<PlayerState.Reconnecting>(c.state.value)
            assertEquals(it + 1, s.attempt)
            esperas += s.delayMs
            assertEquals(false, e.isOpen, "a conexão antiga fecha antes de esperar")
            advanceTimeBy(s.delayMs - 1)
            runCurrent()
            assertEquals(false, e.isOpen)
            advanceTimeBy(1)
            runCurrent()
            assertEquals(true, e.isOpen, "reabre depois da espera")
        }
        assertEquals(listOf(1_000L, 2_000, 4_000, 8_000, 16_000, 30_000, 30_000), esperas)
    }

    @Test
    fun reproducaoEstavelZeraASequencia() = runTest {
        val e = FakeEngine()
        val c = controller(e)
        c.start(request)
        e.listener!!.onFailure(StreamError.Other("x"))
        advanceTimeBy(1_000)
        runCurrent()
        e.listener!!.onPlaying()
        advanceTimeBy(10_000)
        e.listener!!.onFailure(StreamError.Other("x"))
        assertEquals(PlayerState.Reconnecting(1, 1_000), c.state.value)
    }

    @Test
    fun voltaSemAcaoDoUsuario() = runTest {
        val e = FakeEngine()
        val c = controller(e)
        c.start(request)
        e.listener!!.onFailure(StreamError.Unreachable("x"))
        advanceTimeBy(1_000)
        runCurrent()
        e.listener!!.onPlaying()
        assertEquals(PlayerState.Playing, c.state.value)
    }

    @Test
    fun autenticacaoECodecNaoReconectam() = runTest {
        for (erro in listOf(StreamError.AuthenticationFailed(), StreamError.UnsupportedCodec("mjpeg"), StreamError.NoVideo())) {
            val e = FakeEngine()
            val c = controller(e)
            c.start(request)
            e.listener!!.onFailure(erro)
            assertEquals(PlayerState.Failed(erro), c.state.value)
            advanceTimeBy(60_000)
            runCurrent()
            assertEquals(1, e.opens, "não tenta de novo sozinho")
        }
    }

    @Test
    fun decoderProntoSemQuadroParaComFormatoNaoSuportado() = runTest {
        val e = FakeEngine()
        val c = controller(e)
        c.start(request)
        e.listener!!.onInfo(StreamInfo("hevc", 1280, 720, "c2.exynos.hevc.decoder", true))
        advanceTimeBy(FIRST_FRAME_TIMEOUT_MS - 1)
        runCurrent()
        assertEquals(PlayerState.Connecting, c.state.value)
        advanceTimeBy(1)
        runCurrent()
        val s = assertIs<PlayerState.Failed>(c.state.value)
        assertEquals("Formato de vídeo não suportado: hevc", s.error.message)
        assertEquals(false, e.isOpen)
        advanceTimeBy(60_000)
        runCurrent()
        assertEquals(1, e.opens, "não tenta de novo sozinho")
    }

    @Test
    fun primeiroQuadroCancelaOPrazo() = runTest {
        val e = FakeEngine()
        val c = controller(e)
        c.start(request)
        e.listener!!.onInfo(StreamInfo("hevc", 1280, 720, "c2.exynos.hevc.decoder", true))
        advanceTimeBy(FIRST_FRAME_TIMEOUT_MS - 1)
        e.listener!!.onPlaying()
        advanceTimeBy(60_000)
        runCurrent()
        assertEquals(PlayerState.Playing, c.state.value)
    }

    @Test
    fun pararCancelaOPrazoDoPrimeiroQuadro() = runTest {
        val e = FakeEngine()
        val c = controller(e)
        c.start(request)
        e.listener!!.onInfo(StreamInfo("hevc", 1280, 720, "c2.exynos.hevc.decoder", true))
        c.stop()
        advanceTimeBy(60_000)
        runCurrent()
        assertEquals(PlayerState.Idle, c.state.value)
    }

    @Test
    fun pararDuranteAEsperaCancelaAReconexao() = runTest {
        val e = FakeEngine()
        val c = controller(e)
        c.start(request)
        e.listener!!.onFailure(StreamError.Unreachable("x"))
        c.stop()
        assertEquals(PlayerState.Idle, c.state.value)
        advanceTimeBy(60_000)
        runCurrent()
        assertEquals(1, e.opens)
    }

    @Test
    fun pararFechaAConexaoEIgnoraEventosAtrasados() = runTest {
        val e = FakeEngine()
        val c = controller(e)
        c.start(request)
        val antigo = e.listener!!
        c.stop()
        assertEquals(1, e.closes)
        antigo.onPlaying()
        antigo.onFailure(StreamError.Unreachable("x"))
        assertEquals(PlayerState.Idle, c.state.value)
    }

    @Test
    fun tentarDeNovoRecomecaDoZero() = runTest {
        val e = FakeEngine()
        val c = controller(e)
        c.start(request)
        e.listener!!.onFailure(StreamError.AuthenticationFailed())
        c.retry()
        assertEquals(PlayerState.Connecting, c.state.value)
        assertEquals(2, e.opens)
    }

    // Reserva UDP (design D4 da compat-yoosee), com motor falso e tempo virtual.

    private val udpRequest = StreamRequest(
        CameraId.generate(),
        RtspUrl.parse("rtsp://h/onvif1").url.withCredentials("admin", null),
        "rtsp://h/onvif1",
    )

    private fun TestScope.controller(engine: FakeEngine, memory: TransportMemory) =
        PlayerController(engine, backgroundScope, memory) { testScheduler.currentTime }

    private val info = StreamInfo("h264", 1280, 720, "c2.qti.avc.decoder", true)

    @Test
    fun falhaDeTransporteAntesDosDadosTentaUdpNaHora() = runTest {
        val e = FakeEngine()
        val c = controller(e)
        c.start(udpRequest)
        e.listener!!.onConnected()
        e.listener!!.onFailure(StreamError.Unreachable("SETUP 461"), transportSuspect = true)
        assertEquals(listOf(Transport.Tcp, Transport.Udp), e.transports)
        assertEquals(PlayerState.Connecting, c.state.value, "a troca é transparente")
        assertEquals(1, e.closes, "a tentativa TCP fecha antes da UDP")
        e.listener!!.onInfo(info.copy(transport = Transport.Udp))
        e.listener!!.onPlaying()
        assertEquals(PlayerState.Playing, c.state.value)
        assertEquals(Transport.Udp, c.info.value!!.transport)
    }

    @Test
    fun aTrocaAconteceUmaVezPorAbertura() = runTest {
        val e = FakeEngine()
        val c = controller(e)
        c.start(udpRequest)
        e.listener!!.onFailure(StreamError.Unreachable("SETUP 461"), transportSuspect = true)
        e.listener!!.onFailure(StreamError.Unreachable("sem UDP"), transportSuspect = true)
        assertIs<PlayerState.Reconnecting>(c.state.value)
        assertEquals(listOf(Transport.Tcp, Transport.Udp), e.transports, "sem laço de tentativas")
        // A reconexão é uma abertura nova: começa por TCP e pode trocar de novo.
        advanceTimeBy(1_001)
        runCurrent()
        assertEquals(listOf(Transport.Tcp, Transport.Udp, Transport.Tcp), e.transports)
        e.listener!!.onFailure(StreamError.Unreachable("SETUP 461"), transportSuspect = true)
        assertEquals(Transport.Udp, e.transports.last())
    }

    @Test
    fun falhasQueNaoSaoDeTransporteNaoTrocam() = runTest {
        val e = FakeEngine()
        val c = controller(e)
        c.start(udpRequest)
        e.listener!!.onFailure(StreamError.AuthenticationFailed())
        assertIs<PlayerState.Failed>(c.state.value)
        assertEquals(listOf(Transport.Tcp), e.transports)

        c.start(udpRequest)
        e.listener!!.onFailure(StreamError.Unreachable("connect"), transportSuspect = false)
        assertIs<PlayerState.Reconnecting>(c.state.value)
        assertEquals(listOf(Transport.Tcp, Transport.Tcp), e.transports)
    }

    @Test
    fun depoisDosDadosNadaTrocaDeTransporte() = runTest {
        val e = FakeEngine()
        val c = controller(e)
        c.start(udpRequest)
        e.listener!!.onConnected()
        e.listener!!.onData()
        e.listener!!.onFailure(StreamError.Unreachable("queda"), transportSuspect = true)
        assertIs<PlayerState.Reconnecting>(c.state.value)
        assertEquals(listOf(Transport.Tcp), e.transports)
    }

    @Test
    fun semDadosEm5sDepoisDaConexaoTentaUdp() = runTest {
        val e = FakeEngine()
        val c = controller(e)
        c.start(udpRequest)
        e.listener!!.onConnected()
        advanceTimeBy(NO_DATA_TIMEOUT_MS - 1)
        runCurrent()
        assertEquals(listOf(Transport.Tcp), e.transports)
        advanceTimeBy(2)
        runCurrent()
        assertEquals(listOf(Transport.Tcp, Transport.Udp), e.transports)
        assertEquals(PlayerState.Connecting, c.state.value)
        // A tentativa UDP sem dados também: segue a reconexão normal.
        e.listener!!.onConnected()
        advanceTimeBy(NO_DATA_TIMEOUT_MS + 1)
        runCurrent()
        val s = assertIs<PlayerState.Reconnecting>(c.state.value)
        assertEquals(1, s.attempt)
        assertEquals(listOf(Transport.Tcp, Transport.Udp), e.transports)
    }

    @Test
    fun dadosChegandoCancelamAEsperaDe5s() = runTest {
        val e = FakeEngine()
        val c = controller(e)
        c.start(udpRequest)
        e.listener!!.onConnected()
        advanceTimeBy(1_000)
        e.listener!!.onData()
        advanceTimeBy(NO_DATA_TIMEOUT_MS * 2)
        runCurrent()
        assertEquals(listOf(Transport.Tcp), e.transports, "câmera lenta não é câmera sem dados")
        assertEquals(PlayerState.Connecting, c.state.value)
    }

    @Test
    fun semConexaoAEsperaDeDadosNaoCorre() = runTest {
        val e = FakeEngine()
        val c = controller(e)
        c.start(udpRequest)
        advanceTimeBy(NO_DATA_TIMEOUT_MS * 3)
        runCurrent()
        assertEquals(listOf(Transport.Tcp), e.transports, "câmera inacessível não troca de transporte")
        assertEquals(PlayerState.Connecting, c.state.value)
    }

    @Test
    fun prazoDoPrimeiroQuadroContaDaTentativaQueConectou() = runTest {
        val e = FakeEngine()
        val c = controller(e)
        c.start(udpRequest)
        e.listener!!.onConnected()
        e.listener!!.onInfo(info)
        advanceTimeBy(3_000)
        e.listener!!.onFailure(StreamError.Unreachable("SETUP 461"), transportSuspect = true)
        // Tentativa UDP: decoder pronto 3 s depois do início da abertura.
        e.listener!!.onConnected()
        e.listener!!.onData()
        e.listener!!.onInfo(info.copy(transport = Transport.Udp))
        advanceTimeBy(FIRST_FRAME_TIMEOUT_MS - 1)
        runCurrent()
        assertEquals(PlayerState.Connecting, c.state.value, "o prazo não conta a tentativa TCP")
        advanceTimeBy(2)
        runCurrent()
        assertIs<PlayerState.Failed>(c.state.value)
    }

    @Test
    fun transporteQueFuncionouELembradoEnquantoOProcessoVive() = runTest {
        val memory = TransportMemory()
        val e = FakeEngine()
        val c = controller(e, memory)
        c.start(udpRequest)
        e.listener!!.onFailure(StreamError.Unreachable("SETUP 461"), transportSuspect = true)
        e.listener!!.onPlaying()
        assertEquals(Transport.Udp, memory["rtsp://h/onvif1"])

        // Fechar e abrir de novo (mesma memória, outra tela): começa por UDP.
        c.stop()
        val e2 = FakeEngine()
        val c2 = controller(e2, memory)
        c2.start(udpRequest)
        assertEquals(listOf(Transport.Udp), e2.transports)
        // Outra câmera continua começando por TCP.
        c2.start(request)
        assertEquals(Transport.Tcp, e2.transports.last())

        // Se o lembrado falhar antes dos dados, tenta o outro uma vez.
        c2.start(udpRequest)
        e2.listener!!.onFailure(StreamError.Unreachable("sem UDP"), transportSuspect = true)
        assertEquals(listOf(Transport.Udp, Transport.Tcp, Transport.Udp, Transport.Tcp), e2.transports)

        // App reiniciado (memória nova): TCP.
        val e3 = FakeEngine()
        controller(e3, TransportMemory()).start(udpRequest)
        assertEquals(listOf(Transport.Tcp), e3.transports)
    }

    @Test
    fun voltaDoMedia3AoTcpNaTentativaUdpLembraOTransporteEfetivo() = runTest {
        val memory = TransportMemory().apply { remember("rtsp://h/onvif1", Transport.Udp) }
        val e = FakeEngine()
        val c = controller(e, memory)
        c.start(udpRequest)
        assertEquals(listOf(Transport.Udp), e.transports)
        e.listener!!.onConnected()
        e.listener!!.onTransport(Transport.Tcp)
        e.listener!!.onInfo(info.copy(transport = Transport.Tcp))
        e.listener!!.onPlaying()
        assertEquals(PlayerState.Playing, c.state.value)
        assertEquals(Transport.Tcp, memory["rtsp://h/onvif1"], "lembra o que tocou, não o pedido")
        assertEquals(Transport.Tcp, c.info.value!!.transport)
    }

    @Test
    fun voltaDoMedia3AoTcpContaComoATrocaDaAbertura() = runTest {
        val memory = TransportMemory().apply { remember("rtsp://h/onvif1", Transport.Udp) }
        val e = FakeEngine()
        val c = controller(e, memory)
        c.start(udpRequest)
        e.listener!!.onConnected()
        e.listener!!.onTransport(Transport.Tcp)
        advanceTimeBy(NO_DATA_TIMEOUT_MS + 1)
        runCurrent()
        assertIs<PlayerState.Reconnecting>(c.state.value)
        assertEquals(listOf(Transport.Udp), e.transports, "os dois transportes já foram tentados")
    }

    @Test
    fun aEsperaDeDadosSomaADefasagemDoSinalDoMotor() = runTest {
        val e = FakeEngine().apply { dataSignalDelayMs = Media3Engine.DATA_SIGNAL_DELAY_MS }
        val c = controller(e)
        c.start(udpRequest)
        e.listener!!.onConnected()
        advanceTimeBy(NO_DATA_TIMEOUT_MS + Media3Engine.DATA_SIGNAL_DELAY_MS - 1)
        runCurrent()
        assertEquals(listOf(Transport.Tcp), e.transports, "o aviso dos dados pode estar a caminho")
        advanceTimeBy(2)
        runCurrent()
        assertEquals(listOf(Transport.Tcp, Transport.Udp), e.transports)
    }

    @Test
    fun dadosVistosDepoisDos5sDentroDaDefasagemNaoTrocam() = runTest {
        // Câmera TCP que começa a mandar dados em ~4,5 s: o contador em cache
        // só mostra depois dos 5 s.
        val e = FakeEngine().apply { dataSignalDelayMs = Media3Engine.DATA_SIGNAL_DELAY_MS }
        val c = controller(e)
        c.start(udpRequest)
        e.listener!!.onConnected()
        advanceTimeBy(NO_DATA_TIMEOUT_MS + 1_000)
        e.listener!!.onData()
        advanceTimeBy(NO_DATA_TIMEOUT_MS * 2)
        runCurrent()
        assertEquals(listOf(Transport.Tcp), e.transports)
        assertEquals(PlayerState.Connecting, c.state.value)
    }

    @Test
    fun voltaDoMedia3AoTcpRecomecaAEsperaDeDados() = runTest {
        val memory = TransportMemory().apply { remember("rtsp://h/onvif1", Transport.Udp) }
        val e = FakeEngine()
        val c = controller(e, memory)
        c.start(udpRequest)
        e.listener!!.onConnected()
        // O Media3 desiste do UDP no prazo dele e abre a conexão TCP.
        advanceTimeBy(NO_DATA_TIMEOUT_MS - 100)
        e.listener!!.onTransport(Transport.Tcp)
        advanceTimeBy(NO_DATA_TIMEOUT_MS - 1)
        runCurrent()
        assertEquals(PlayerState.Connecting, c.state.value, "o TCP tem os próprios 5 s")
        e.listener!!.onData()
        e.listener!!.onPlaying()
        assertEquals(PlayerState.Playing, c.state.value)
        assertEquals(Transport.Tcp, memory["rtsp://h/onvif1"])
        assertEquals(listOf(Transport.Udp), e.transports)
    }

    @Test
    fun pararDuranteAReservaEncerraEIgnoraEventosAtrasados() = runTest {
        val e = FakeEngine()
        val c = controller(e)
        c.start(udpRequest)
        val tcp = e.listener!!
        tcp.onFailure(StreamError.Unreachable("SETUP 461"), transportSuspect = true)
        val udp = e.listener!!
        c.stop()
        assertEquals(PlayerState.Idle, c.state.value)
        assertEquals(false, e.isOpen)
        udp.onConnected()
        udp.onTransport(Transport.Tcp)
        udp.onPlaying()
        tcp.onFailure(StreamError.Unreachable("atrasado"), transportSuspect = true)
        advanceTimeBy(NO_DATA_TIMEOUT_MS * 2)
        runCurrent()
        assertEquals(PlayerState.Idle, c.state.value)
        assertEquals(2, e.opens)
    }
}

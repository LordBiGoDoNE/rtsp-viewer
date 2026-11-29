package rtspviewer.app.player

import android.graphics.SurfaceTexture
import android.net.TrafficStats
import android.os.Process
import android.view.Surface
import androidx.test.ext.junit.runners.AndroidJUnit4
import androidx.test.platform.app.InstrumentationRegistry
import java.io.BufferedReader
import java.io.InputStreamReader
import java.net.InetAddress
import java.net.ServerSocket
import java.net.Socket
import java.util.Collections
import java.util.concurrent.atomic.AtomicLong
import kotlin.concurrent.thread
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.cancel
import kotlinx.coroutines.flow.first
import kotlinx.coroutines.runBlocking
import kotlinx.coroutines.withContext
import kotlinx.coroutines.withTimeout
import org.junit.After
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Assume.assumeTrue
import org.junit.Before
import org.junit.Test
import org.junit.runner.RunWith
import rtspviewer.core.application.StreamError
import rtspviewer.core.application.StreamRequest
import rtspviewer.core.domain.CameraId
import rtspviewer.core.domain.ConnectionUrl
import rtspviewer.core.domain.Password
import rtspviewer.core.domain.RtspUrl

/**
 * Reserva UDP com o Media3 de verdade (design D4 da `compat-yoosee`).
 *
 * - Servidor RTSP falso no próprio processo: aceitar o `PLAY` por TCP sem
 *   mandar nada, ou fechar no `SETUP`. Roda sempre.
 * - Câmera só UDP (`-e rtspUdpBase rtsp://<host>:8556`): o TCP recusado com
 *   461 leva ao UDP. O vídeo por UDP só é exigido com `-e udpVideo true`:
 *   pelo NAT do emulador e pelo Docker Desktop o RTP por UDP não chega
 *   (design D4); no celular, com o MediaMTX rodando direto no PC, chega.
 * - Câmera normal (`-e rtspBase`): continua só em TCP.
 */
@RunWith(AndroidJUnit4::class)
class ReservaUdpTest {
    private val instrumentation = InstrumentationRegistry.getInstrumentation()
    private val args = InstrumentationRegistry.getArguments()
    private val base: String? = args.getString("rtspBase")
    private val udpBase: String? = args.getString("rtspUdpBase")
    private val udpVideo = args.getString("udpVideo") == "true"
    private lateinit var scope: CoroutineScope
    private lateinit var engine: Recording
    private lateinit var memory: TransportMemory
    private lateinit var controller: PlayerController
    private lateinit var texture: SurfaceTexture
    private val servers = Collections.synchronizedList(mutableListOf<ServerSocket>())

    /**
     * Bytes recebidos que o motor vê. Com a câmera de verdade, o padrão
     * (`TrafficStats` do UID). Com o servidor falso, por padrão, os bytes que
     * ele mandou: o teste não depende do tráfego dos outros testes. O
     * `sobraDeTrafego...` usa o contador de verdade de propósito.
     */
    @Volatile private var rx: () -> Long = { TrafficStats.getUidRxBytes(Process.myUid()) }

    /** Registra os transportes tentados e os sinais de conexão e dados. */
    private class Recording(private val real: Media3Engine) : VideoEngine {
        val transports: MutableList<Transport> = Collections.synchronizedList(mutableListOf())
        val signals: MutableList<String> = Collections.synchronizedList(mutableListOf())

        override val dataSignalDelayMs: Long get() = real.dataSignalDelayMs

        override fun open(url: ConnectionUrl, transport: Transport, listener: VideoEngine.Listener) {
            transports += transport
            real.open(
                url,
                transport,
                object : VideoEngine.Listener by listener {
                    override fun onConnected() {
                        signals += "conectou $transport"
                        listener.onConnected()
                    }

                    override fun onData() {
                        signals += "dados $transport"
                        listener.onData()
                    }

                    override fun onTransport(transport: Transport) {
                        signals += "transporte $transport"
                        listener.onTransport(transport)
                    }

                    override fun onFailure(error: StreamError, transportSuspect: Boolean) {
                        signals += "falha $transport: $error"
                        listener.onFailure(error, transportSuspect)
                    }
                },
            )
        }

        override fun close() = real.close()
    }

    @Before
    fun prepara() {
        scope = CoroutineScope(SupervisorJob() + Dispatchers.Main.immediate)
        memory = TransportMemory()
        instrumentation.runOnMainSync {
            texture = SurfaceTexture(0)
            engine = Recording(Media3Engine(instrumentation.targetContext) { rx() }.apply { setSurface(Surface(texture)) })
            controller = PlayerController(engine, scope, memory)
        }
    }

    @After
    fun limpa() {
        instrumentation.runOnMainSync {
            controller.stop()
            texture.release()
        }
        scope.cancel()
        servers.forEach { runCatching { it.close() } }
    }

    private fun request(url: String, user: String? = null, pass: String? = null): StreamRequest {
        val parsed = RtspUrl.parse(url).url
        return StreamRequest(CameraId.generate(), parsed.withCredentials(user, pass?.let(::Password)), parsed.toString())
    }

    private fun abre(req: StreamRequest) = runBlocking { withContext(Dispatchers.Main) { controller.start(req) } }

    private fun <T> espera(ms: Long, bloco: suspend () -> T): T = runBlocking { withTimeout(ms) { bloco() } }

    /** Espera [cond] por até [ms]; senão falha com [msg] (o estado observado). */
    private fun esperaAte(ms: Long, msg: () -> String, cond: () -> Boolean) {
        val fim = System.nanoTime() + ms * 1_000_000
        while (!cond()) {
            if (System.nanoTime() > fim) throw AssertionError("${ms} ms sem a condição: ${msg()}")
            Thread.sleep(20)
        }
    }

    private fun reconectandoOuFalha() = espera(20_000) {
        controller.state.first { it is PlayerState.Reconnecting || it is PlayerState.Failed }
    }

    // Servidor RTSP falso, no próprio processo.

    private enum class TcpSetup { AcceptSilent, Close }

    /**
     * Servidor RTSP mínimo em 127.0.0.1; devolve a URL e o registro das
     * conexões e dos pedidos. O `SETUP` por UDP recebe 461. Com
     * [describeDelayMs], a resposta ao `DESCRIBE` demora (câmera lenta).
     */
    private fun fakeRtsp(
        mode: TcpSetup,
        describeDelayMs: Long = 0,
        contaPeloServidor: Boolean = true,
    ): Pair<String, List<String>> {
        // No Android, `getLoopbackAddress()` é o `::1`; a URL usa o IPv4.
        val server = ServerSocket(0, 8, InetAddress.getByName("127.0.0.1")).also { servers += it }
        val url = "rtsp://127.0.0.1:${server.localPort}/x"
        val log = Collections.synchronizedList(mutableListOf<String>())
        val sent = AtomicLong()
        if (contaPeloServidor) rx = { sent.get() }
        thread(isDaemon = true) {
            while (true) {
                val conn = runCatching { server.accept() }.getOrNull() ?: return@thread
                log += "conexão"
                thread(isDaemon = true) {
                    // Exceção solta numa thread derruba o processo de teste.
                    runCatching { atende(conn, mode, describeDelayMs, url, log, sent) }
                }
            }
        }
        return url to log
    }

    private fun atende(conn: Socket, mode: TcpSetup, describeDelayMs: Long, url: String, log: MutableList<String>, sent: AtomicLong) {
        conn.use { c ->
            val reader = BufferedReader(InputStreamReader(c.getInputStream(), Charsets.ISO_8859_1))
            val out = c.getOutputStream()
            while (true) {
                val head = mutableListOf<String>()
                while (true) {
                    val line = reader.readLine() ?: return
                    if (line.isEmpty()) break
                    head += line
                }
                val method = head.first().substringBefore(' ')
                fun header(name: String) =
                    head.firstOrNull { it.startsWith("$name:", ignoreCase = true) }?.substringAfter(':')?.trim().orEmpty()
                val cseq = header("CSeq")
                val tcp = header("Transport").contains("TCP")
                log += if (method == "SETUP") "SETUP ${if (tcp) "tcp" else "udp"}" else method
                val reply = when {
                    method == "OPTIONS" ->
                        "RTSP/1.0 200 OK\r\nCSeq: $cseq\r\nPublic: OPTIONS, DESCRIBE, SETUP, PLAY, TEARDOWN, GET_PARAMETER\r\n\r\n"
                    method == "DESCRIBE" -> {
                        if (describeDelayMs > 0) Thread.sleep(describeDelayMs)
                        log += "DESCRIBE respondido"
                        val sdp = "v=0\r\no=- 0 0 IN IP4 127.0.0.1\r\ns=falsa\r\nc=IN IP4 0.0.0.0\r\nt=0 0\r\n" +
                            "m=video 0 RTP/AVP 96\r\na=rtpmap:96 H264/90000\r\n" +
                            "a=fmtp:96 packetization-mode=1;profile-level-id=42A01E;sprop-parameter-sets=Z0IACpZTBYmI,aMljiA==\r\n" +
                            "a=control:trackID=0\r\n"
                        "RTSP/1.0 200 OK\r\nCSeq: $cseq\r\nContent-Base: $url/\r\nContent-Type: application/sdp\r\n" +
                            "Content-Length: ${sdp.length}\r\n\r\n$sdp"
                    }
                    method == "SETUP" && tcp && mode == TcpSetup.Close -> return
                    method == "SETUP" && tcp ->
                        "RTSP/1.0 200 OK\r\nCSeq: $cseq\r\nTransport: RTP/AVP/TCP;unicast;interleaved=0-1\r\nSession: 1234;timeout=60\r\n\r\n"
                    method == "SETUP" -> "RTSP/1.0 461 Unsupported Transport\r\nCSeq: $cseq\r\n\r\n"
                    method == "PLAY" ->
                        "RTSP/1.0 200 OK\r\nCSeq: $cseq\r\nSession: 1234\r\nRange: npt=0.000-\r\n\r\n"
                    else -> "RTSP/1.0 200 OK\r\nCSeq: $cseq\r\nSession: 1234\r\n\r\n"
                }
                val bytes = reply.toByteArray(Charsets.ISO_8859_1)
                out.write(bytes)
                out.flush()
                sent.addAndGet(bytes.size.toLong())
            }
        }
    }

    @Test
    fun cameraAceitaTcpENaoMandaVideoTentaUdpDepoisDe5s() {
        val (url, log) = fakeRtsp(TcpSetup.AcceptSilent)
        val inicio = System.nanoTime()
        abre(request(url))
        val s = reconectandoOuFalha()
        val segundos = (System.nanoTime() - inicio) / 1e9
        assertEquals("$s ${engine.signals} $log", listOf(Transport.Tcp, Transport.Udp), engine.transports.toList())
        assertTrue("o TCP chegou ao PLAY: $log", log.toList().windowed(2).any { it == listOf("SETUP tcp", "PLAY") })
        assertTrue("conectou: ${engine.signals}", "conectou Tcp" in engine.signals)
        assertFalse("sem dados: ${engine.signals}", "dados Tcp" in engine.signals)
        assertTrue("esperou os 5 s: $segundos", segundos >= NO_DATA_TIMEOUT_MS / 1000.0)
        assertTrue(s.toString(), s is PlayerState.Reconnecting)
    }

    @Test
    fun conexaoFechadaNoSetupTcpTentaUdp() {
        // A conexão RTSP fechada no SETUP não chega ao player como erro no
        // Media3 1.11 (visto no celular, 2026-11-29): quem troca é a espera
        // sem dados (5 s mais a defasagem do contador), contada da resposta
        // ao DESCRIBE.
        val (url, log) = fakeRtsp(TcpSetup.Close)
        val inicio = System.nanoTime()
        abre(request(url))
        esperaAte(NO_DATA_TIMEOUT_MS + Media3Engine.DATA_SIGNAL_DELAY_MS + 3_000, { "${engine.transports} ${engine.signals} $log" }) { engine.transports.size >= 2 }
        val segundos = (System.nanoTime() - inicio) / 1e9
        assertEquals("${engine.signals} $log", listOf(Transport.Tcp, Transport.Udp), engine.transports.toList())
        assertTrue("conectou: ${engine.signals}", "conectou Tcp" in engine.signals)
        assertTrue("trocou em $segundos s ($log)", segundos < (NO_DATA_TIMEOUT_MS + Media3Engine.DATA_SIGNAL_DELAY_MS) / 1000.0 + 1.5)
    }

    @Test
    fun sobraDeTrafegoDaSessaoAnteriorNaoContaComoDados() {
        // Vídeo tocando e, logo depois, uma câmera que aceita TCP e não manda
        // nada, com a contagem de verdade (TrafficStats do UID): o que ainda
        // chega da sessão anterior não pode cancelar a espera de 5 s.
        assumeTrue("defina -e rtspBase rtsp://<host>:8554", base != null)
        abre(request("$base/h264"))
        espera(10_000) { controller.state.first { it == PlayerState.Playing } }
        val (url, log) = fakeRtsp(TcpSetup.AcceptSilent, contaPeloServidor = false)
        engine.transports.clear()
        engine.signals.clear()
        abre(request(url))
        val s = reconectandoOuFalha()
        assertEquals("$s ${engine.signals} $log", listOf(Transport.Tcp, Transport.Udp), engine.transports.toList())
        assertFalse("sem dados: ${engine.signals}", "dados Tcp" in engine.signals)
        assertTrue(s.toString(), s is PlayerState.Reconnecting)
    }

    @Test
    fun cameraLentaNoDescribeNaoTrocaDeTransporteAntesDaResposta() {
        // A câmera aceita o TCP e demora mais que os 5 s para responder ao
        // DESCRIBE: ainda não há conexão RTSP, então não há troca.
        val (url, log) = fakeRtsp(TcpSetup.AcceptSilent, describeDelayMs = 7_000)
        abre(request(url))
        Thread.sleep(6_500)
        assertFalse("o DESCRIBE ainda não foi respondido: $log", "DESCRIBE respondido" in log)
        assertEquals("sem troca antes do DESCRIBE: $log ${engine.signals}", listOf(Transport.Tcp), engine.transports.toList())
        assertTrue("sem sinal de conexão antes do DESCRIBE: ${engine.signals}", engine.signals.isEmpty())
        assertEquals(PlayerState.Connecting, controller.state.value)
    }

    @Test
    fun udpRecusadoComVoltaDoMedia3AoTcpContaComoTcp() {
        // Transporte lembrado UDP; a câmera responde 461 ao SETUP por UDP e o
        // Media3 volta sozinho ao TCP, numa conexão nova, na mesma tentativa.
        val (url, log) = fakeRtsp(TcpSetup.AcceptSilent)
        val req = request(url)
        memory.remember(req.displayUrl, Transport.Udp)
        abre(req)
        esperaAte(4_000, { "${engine.signals} $log" }) {
            "transporte Tcp" in engine.signals && log.toList().windowed(2).any { it == listOf("SETUP tcp", "PLAY") }
        }
        assertEquals("ainda na tentativa UDP do controlador", listOf(Transport.Udp), engine.transports.toList())
        assertEquals("duas conexões: $log", 2, log.count { it == "conexão" })
        // Sem dados no TCP: a abertura já tentou os dois transportes.
        val s = reconectandoOuFalha()
        assertTrue(s.toString(), s is PlayerState.Reconnecting)
        assertEquals("${engine.signals} $log", listOf(Transport.Udp), engine.transports.toList())
    }

    @Test
    fun cameraTcpComUdpLembradoMostraELembraOTransporteEfetivo() {
        // UDP lembrado numa câmera que aceita TCP: se o RTP por UDP não chega
        // (Docker Desktop, NAT do emulador), o Media3 ou o controlador voltam
        // ao TCP; a tela e a memória dizem o transporte que tocou.
        assumeTrue("defina -e rtspBase rtsp://<host>:8554", base != null)
        val req = request("$base/h264")
        memory.remember(req.displayUrl, Transport.Udp)
        abre(req)
        espera(15_000) { controller.state.first { it == PlayerState.Playing } }
        val info = espera(5_000) { controller.info.first { it != null }!! }
        val tocou = if ("transporte Tcp" in engine.signals || engine.transports.last() == Transport.Tcp) Transport.Tcp else Transport.Udp
        assertEquals("${engine.signals} ${engine.transports}", tocou, info.transport)
        assertEquals(tocou, memory[req.displayUrl])
    }

    // Câmera falsa só UDP (mediamtx-udp).

    @Test
    fun cameraSoUdpRecusaTcpEOPlayerTentaUdp() {
        assumeTrue("defina -e rtspUdpBase rtsp://<host>:8556", udpBase != null)
        abre(request("$udpBase/onvif1", "admin", "yoosee123"))
        espera(5_000) { while (engine.transports.size < 2) kotlinx.coroutines.delay(20) }
        assertEquals(listOf(Transport.Tcp, Transport.Udp), engine.transports.toList())
    }

    @Test
    fun cameraSoUdpReproduzPorUdpEReabrirComecaPorUdp() {
        assumeTrue("defina -e rtspUdpBase e -e udpVideo true", udpBase != null && udpVideo)
        val req = request("$udpBase/onvif1", "admin", "yoosee123")
        abre(req)
        espera(10_000) { controller.state.first { it == PlayerState.Playing } }
        val info = espera(5_000) { controller.info.first { it != null }!! }
        assertEquals(Transport.Udp, info.transport)
        assertEquals(1280, info.width)
        assertEquals(listOf(Transport.Tcp, Transport.Udp), engine.transports.toList())

        engine.transports.clear()
        abre(req)
        espera(10_000) { controller.state.first { it == PlayerState.Playing } }
        assertEquals("começa pelo transporte lembrado", listOf(Transport.Udp), engine.transports.toList())
    }

    @Test
    fun senhaErradaNaCameraSoUdpNaoTrocaNemReconecta() {
        assumeTrue("defina -e rtspUdpBase rtsp://<host>:8556", udpBase != null)
        abre(request("$udpBase/onvif1", "admin", "errada"))
        val s = reconectandoOuFalha()
        assertTrue(s.toString(), s is PlayerState.Failed && s.error is StreamError.AuthenticationFailed)
        assertEquals(listOf(Transport.Tcp), engine.transports.toList())
    }

    // Câmera normal: nada muda.

    @Test
    fun cameraTcpContinuaEmTcpComDadosDetectados() {
        assumeTrue("defina -e rtspBase rtsp://<host>:8554", base != null)
        abre(request("$base/h264"))
        espera(10_000) { controller.state.first { it == PlayerState.Playing } }
        val info = espera(5_000) { controller.info.first { it != null }!! }
        assertEquals(Transport.Tcp, info.transport)
        assertEquals(listOf(Transport.Tcp), engine.transports.toList())
        assertTrue("conexão sinalizada: ${engine.signals}", "conectou Tcp" in engine.signals)
    }
}

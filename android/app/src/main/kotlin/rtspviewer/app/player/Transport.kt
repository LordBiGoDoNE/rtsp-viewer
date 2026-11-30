package rtspviewer.app.player

/**
 * Transporte do RTP (design D4 da `compat-yoosee`): TCP primeiro e UDP como
 * reserva. Detalhe do adaptador de vídeo; o `core` não sabe dele.
 */
enum class Transport(val label: String) {
    Tcp("TCP"),
    Udp("UDP"),
    ;

    val other: Transport get() = if (this == Tcp) Udp else Tcp
}

/**
 * Transporte que deu o primeiro quadro, por câmera (chave: URL sem
 * credenciais), enquanto o processo viver. Nada vai para disco: reiniciar o
 * app volta ao TCP. Uma instância por processo, no `AppContainer`.
 */
class TransportMemory {
    private val byCamera = mutableMapOf<String, Transport>()

    @Synchronized
    operator fun get(displayUrl: String): Transport? = byCamera[displayUrl]

    @Synchronized
    fun remember(displayUrl: String, transport: Transport) {
        byCamera[displayUrl] = transport
    }
}

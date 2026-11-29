package rtspviewer.app.player

/**
 * Decide, pelas leituras do contador de bytes recebidos pelo app, se chegaram
 * dados da câmera depois da conexão (design D4 da `compat-yoosee`).
 *
 * O contador do UID não serve cru:
 * - no Android novo ele vem de um cache, atualizado mais ou menos a cada
 *   segundo (visto no celular, Android 17: uma mudança a cada ~970 ms). A
 *   primeira mudança depois da conexão pode trazer o que a sessão anterior
 *   recebeu antes de fechar (centenas de KB), e não a câmera nova;
 * - ele soma todo o tráfego do app, e um pico curto de outro recurso não é
 *   vídeo.
 *
 * Por isso: a primeira mudança vira a linha de base, e só contam como dados
 * [minBytes] ou mais depois dela, crescendo em [minReadings] leituras
 * diferentes. Uma câmera com pouco tráfego (GOP longo, poucos quadros) continua
 * contando: o que importa é o tráfego seguir chegando, não o volume. Com o
 * cache de 1 s, o sinal sai em 2 a 3 s, dentro dos 5 s da espera.
 */
class DataSignal(
    private val minBytes: Long = DATA_BYTES,
    private val minReadings: Int = DATA_READINGS,
) {
    private var baseline = 0L
    private var last = 0L
    private var started = false
    private var rebased = false
    private var growths = 0

    /** Registra uma leitura do contador; `true` quando já contam como dados. */
    fun reading(bytes: Long): Boolean {
        if (!started) {
            started = true
            baseline = bytes
            last = bytes
            return false
        }
        if (bytes == last) return arrived(bytes)
        if (!rebased) {
            rebased = true
            baseline = bytes
        } else if (bytes > last) {
            growths++
        }
        last = bytes
        return arrived(bytes)
    }

    private fun arrived(bytes: Long) = rebased && growths >= minReadings && bytes - baseline >= minBytes

    companion object {
        /** Bytes depois da linha de base que contam como dado (as respostas RTSP somam menos de 1 KB). */
        const val DATA_BYTES = 4_096L

        /** Leituras crescentes depois da linha de base. */
        const val DATA_READINGS = 2
    }
}

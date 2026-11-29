package rtspviewer.app.player

/**
 * Decide, pelas leituras do contador de bytes recebidos pelo app, se chegaram
 * dados da câmera depois da conexão (design D4 da `compat-yoosee`).
 *
 * O contador do UID não serve cru: no Android novo ele vem de um cache,
 * atualizado mais ou menos a cada segundo (visto no celular, Android 17: uma
 * mudança a cada ~970 ms). A primeira atualização depois da conexão pode
 * trazer o que a sessão anterior recebeu antes de fechar (centenas de KB), e
 * não a câmera nova.
 *
 * Regra:
 * - a primeira mudança do contador nos primeiros [staleWindowMs] vira a linha
 *   de base: pode ser a sobra da sessão anterior, e não dá para distinguir;
 * - fora isso, contam como dados [minBytes] ou mais acima da linha de base,
 *   numa única leitura.
 *
 * Assim, dados que começam a qualquer momento aparecem no máximo uma
 * atualização do cache depois (duas, se começarem dentro da janela). O
 * controlador espera essa defasagem além dos 5 s
 * ([VideoEngine.dataSignalDelayMs]).
 */
class DataSignal(
    private val minBytes: Long = DATA_BYTES,
    private val staleWindowMs: Long = STALE_WINDOW_MS,
) {
    private var baseline = 0L
    private var last = 0L
    private var started = false
    private var changed = false

    /**
     * Registra uma leitura do contador, [elapsedMs] depois da primeira;
     * devolve `true` quando já contam como dados.
     */
    fun reading(bytes: Long, elapsedMs: Long): Boolean {
        if (!started) {
            started = true
            baseline = bytes
            last = bytes
            return false
        }
        if (bytes != last) {
            if (!changed && elapsedMs < staleWindowMs) baseline = bytes
            changed = true
            last = bytes
        }
        return bytes - baseline >= minBytes
    }

    companion object {
        /** Bytes acima da linha de base que contam como dado (as respostas RTSP somam menos de 1 KB). */
        const val DATA_BYTES = 4_096L

        /**
         * Janela da sobra: a primeira atualização do cache (~1 s) mais a folga
         * de duas leituras. Com cache mais longo que isso, a sobra pode contar
         * como dado.
         */
        const val STALE_WINDOW_MS = 1_500L
    }
}

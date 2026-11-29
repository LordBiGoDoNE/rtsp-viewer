package rtspviewer.app.player

import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertNull
import kotlin.test.assertTrue

class DataSignalTest {
    /**
     * Simula o contador do celular: um cache atualizado a cada [cacheMs], a
     * primeira vez [phaseMs] depois da conexão, lido a cada
     * [Media3Engine.DATA_POLL_MS]. [staleBytes] chegaram à sessão anterior
     * antes da conexão e ainda não estavam no cache. A câmera manda
     * [bytesPerSecond] (padrão: 256 kbit/s) a partir de [dataStartMs] (`null`: nada).
     * Devolve quando o sinal saiu, em ms depois da conexão, ou `null`.
     */
    private fun simula(
        dataStartMs: Long?,
        phaseMs: Long,
        staleBytes: Long = 0,
        bytesPerSecond: Long = 32_000,
        cacheMs: Long = 1_000,
        ateMs: Long = 15_000,
    ): Long? {
        fun real(t: Long): Long {
            val dados = if (dataStartMs == null || t <= dataStartMs) 0 else (t - dataStartMs) * bytesPerSecond / 1_000
            return 1_000_000 + staleBytes + dados
        }
        fun cache(t: Long): Long {
            if (t < phaseMs) return 1_000_000 // antes da primeira atualização: sem a sobra
            val ultima = phaseMs + (t - phaseMs) / cacheMs * cacheMs
            return real(ultima)
        }
        val s = DataSignal()
        s.reading(cache(0), 0)
        var t = Media3Engine.DATA_POLL_MS
        while (t <= ateMs) {
            if (s.reading(cache(t), t)) return t
            t += Media3Engine.DATA_POLL_MS
        }
        return null
    }

    /** Hora da decisão "sem dados" do controlador, desde a conexão. */
    private val decisao = NO_DATA_TIMEOUT_MS + Media3Engine.DATA_SIGNAL_DELAY_MS

    private val fases = (0L until 1_000L step 100L)

    @Test
    fun sobraDaSessaoAnteriorNaoContaComoDados() {
        // Como no celular: 271 KB da sessão anterior na primeira atualização.
        for (fase in fases) assertNull(simula(null, fase, staleBytes = 271_300), "fase $fase")
    }

    @Test
    fun dadosQueComecamAntesDos5sChegamAntesDaDecisao() {
        for (fase in fases) {
            for (inicio in listOf(0L, 500, 1_000, 1_500, 2_000, 3_000, 4_000, 4_500, 4_900)) {
                for (sobra in listOf(0L, 271_300)) {
                    val t = simula(inicio, fase, staleBytes = sobra)
                    assertTrue(t != null && t < decisao, "início $inicio, fase $fase, sobra $sobra: sinal em $t, decisão em $decisao")
                }
            }
        }
    }

    @Test
    fun dadosEm2sE4sSaemUmaAtualizacaoDepois() {
        // Cache de 1 s, primeira atualização 600 ms depois da conexão.
        assertEquals(2_600, simula(2_000, 600))
        assertEquals(4_600, simula(4_000, 600))
        // Pior fase: os dados entram logo depois de uma atualização.
        assertEquals(3_200, simula(2_050, 50))
    }

    @Test
    fun cameraComPoucoTrafegoAindaContaComoDados() {
        // 64 kbit/s (GOP longo, poucos quadros) a partir de 3 s.
        val t = simula(3_000, 300, bytesPerSecond = 8_000)
        assertTrue(t != null && t < decisao, "sinal em $t")
    }

    @Test
    fun semCacheOsPrimeirosPacotesSoAtrasamUmaLeitura() {
        val s = DataSignal()
        s.reading(0, 0)
        assertEquals(false, s.reading(3_000, 200), "primeira mudança na janela vira a base")
        assertEquals(false, s.reading(6_000, 400))
        assertEquals(true, s.reading(9_000, 600))
    }

    @Test
    fun foraDaJanelaUmaMudancaBastaSeTiver4KB() {
        val s = DataSignal()
        s.reading(0, 0)
        assertEquals(false, s.reading(1_000, 2_000), "mensagens RTSP não bastam")
        assertEquals(true, s.reading(5_000, 3_000))
    }
}

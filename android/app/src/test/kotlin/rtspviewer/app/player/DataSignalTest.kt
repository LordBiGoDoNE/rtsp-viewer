package rtspviewer.app.player

import kotlin.test.Test
import kotlin.test.assertFalse
import kotlin.test.assertTrue

class DataSignalTest {
    /** Leituras do contador; devolve o resultado de cada uma. */
    private fun DataSignal.leituras(vararg bytes: Long) = bytes.map(::reading)

    @Test
    fun sobraDaSessaoAnteriorNoCacheNaoContaComoDados() {
        // Como no celular: o contador em cache muda uma vez com o que a sessão
        // anterior recebeu antes de fechar e depois fica parado.
        val s = DataSignal()
        val r = s.leituras(1_000_000, 1_000_000, 1_000_000, 1_271_300) + List(25) { s.reading(1_271_300) }
        assertTrue(r.none { it }, "a câmera nova não mandou nada")
    }

    @Test
    fun picoCurtoDeOutroTrafegoNaoContaComoDados() {
        val s = DataSignal()
        // Primeira mudança vira a base; um pico isolado depois dela não basta.
        val r = s.leituras(0, 0, 500, 500, 60_000) + List(20) { s.reading(60_000) }
        assertTrue(r.none { it })
    }

    @Test
    fun videoChegandoContaComoDados() {
        // Cache de ~1 s, leitura a cada 200 ms: base em 1 s, dados em 2 a 3 s.
        val s = DataSignal()
        val leituras = listOf(0L, 0, 0, 0, 0, 800_000, 800_000, 800_000, 800_000, 800_000, 1_600_000, 1_600_000, 1_600_000, 1_600_000, 1_600_000, 2_400_000)
        val r = leituras.map(s::reading)
        assertTrue(r.last(), "três atualizações do cache com vídeo")
        assertFalse(r.dropLast(1).any { it })
    }

    @Test
    fun cameraComPoucoTrafegoAindaContaComoDados() {
        // GOP longo ou poucos quadros: pouco volume, mas seguindo.
        val s = DataSignal()
        val r = s.leituras(0, 100, 2_100, 4_100, 6_100)
        assertFalse(r[3], "duas leituras crescentes, mas só 4.000 bytes depois da base")
        assertTrue(r[4])
    }

    @Test
    fun semCacheOsPrimeirosPacotesSoAtrasamUmaLeitura() {
        val s = DataSignal()
        val r = s.leituras(0, 3_000, 6_000, 9_000)
        assertFalse(r[2])
        assertTrue(r[3])
    }
}

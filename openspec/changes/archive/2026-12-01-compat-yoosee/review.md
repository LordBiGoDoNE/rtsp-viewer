# Revisão: compat-yoosee

Issue: [#31](https://github.com/LordBiGoDoNE/rtsp-viewer/issues/31). Épica: `epic/compat-yoosee` (`2c64602`), criada da `main` `3c1a290`.
Implementação autorizada (grupos 1–4). Teste local pelo usuário: sim, no desktop e no celular.

## Cadeia de PRs

| Grupo | PR | Base | Head |
| --- | --- | --- | --- |
| 1. Fabricante Yoosee e porta ONVIF 5000 | #32 | `epic/compat-yoosee` | `task/compat-yoosee/fabricante` (`e3f6961`) |
| 2. Câmera só UDP e reserva UDP no desktop | #33 | `task/compat-yoosee/fabricante` | `task/compat-yoosee/udp-desktop` (`981d459`) |
| 3. Reserva UDP no Android | #34 | `task/compat-yoosee/udp-desktop` | `task/compat-yoosee/udp-android` (`ac4de27`) |
| 4. Fechamento | #35 | `task/compat-yoosee/udp-android` | `task/compat-yoosee/fechamento` (`03526e3`) |

## Revisões por grupo

Revisor: `group-reviewer` (Sonnet). Correções: `finding-fixer` (Opus). Rodada extra quando a correção tocou área crítica ou passou de ~100 linhas.

| Grupo | Achados | Triagem |
| --- | --- | --- |
| 1 | Nenhum bloqueador, alto ou médio. Baixos: a dica da Yoosee aparece sempre na escolha de fabricante (é o que a spec pede); a dica da busca no Slint sem teste próprio; testes na porta 5000 se ignoram se a porta estiver ocupada | nada a corrigir |
| 2 | M1: o prazo de 5 s cobria a análise dos streams e trocava para UDP uma câmera TCP lenta com pacotes chegando. Baixos: `DESCRIBE` 4xx/5xx também troca uma vez; firewall fora do README; teste de senha errada por tempo | M1 corrigido em `afd2c9a` (prazo cumprido no primeiro pacote de vídeo, `AVSTREAM_EVENT_FLAG_NEW_PACKETS`); rodada extra (`unsafe` e concorrência) sem bloqueador, alto ou médio; baixos registrados no ADR 0002 e no README (4.1) |
| 2 (teste do agente) | Parar durante a análise dos streams passava de 1 s sob carga; teste de senha errada frágil (atraso aleatório do 401 no MediaMTX) | corrigidos em `47afeb8` (parada conferida depois da análise; 22 de 22 dentro de 1 s sob sobrecarga) e `981d459` (prova por repassador TCP: uma conexão, `DESCRIBE` sem `SETUP`); médios, sem nova revisão |
| 3 | M1: "conectou" disparava com a timeline placeholder, antes do `DESCRIBE`; M2: fallback interno do Media3 tocava em TCP com a tela dizendo UDP; achado do `finding-fixer`: sobra de tráfego da sessão anterior contava como dados | corrigidos em `4e514c8` e `9ff9db8`; rodada extra sobre `34ff562..9ff9db8` e `a31fe38`: resolvidos |
| 3 (rodada extra) | N1 (médio): o atraso do `DataSignal` podia trocar uma câmera TCP lenta para começar | corrigido em `ac4de27` (folga de 1,5 s, decisão aos 6,5 s da conexão; espera recomeça na volta interna do Media3 ao TCP); sem nova revisão, coberto pela revisão final |
| 4 | Nenhum bloqueador, alto ou médio. Baixos: README dizia 5 s sem citar os 6,5 s do Android; reinício voltando ao TCP não observado no celular; firewall para o celular só no roteiro | registrados no PR #35; o primeiro foi tratado na correção da revisão final |

## Revisão final

- **Revisor:** `spec-reviewer` (Claude Opus 5.5, esforço medium), em contexto novo, somente leitura.
- **Diff:** cadeia completa `2c64602..0ccca50` contra a épica, e épica contra `main` (`3c1a290`).
- **Achados:** nenhum bloqueador nem alto.
  - **M1 (médio, documentação):** com o firewall bloqueando o UDP, o app fica em "Reconectando (tentativa N)…", e não com a mensagem que o README citava. Corrigido em `03526e3` (README, roteiros e tarefas 3.4/4.4).
  - **B1 (baixo):** uma câmera que fica muda no `SETUP` por TCP (sem resposta, sem fechar) não troca de transporte no desktop. Registrado como limite no ADR 0002.
  - **B2 (baixo):** suspeita de redirecionamento RTSP no Media3 contornando a regra. Refutada pelo bytecode do Media3 1.11.1.
- **Reverificação:** pela triagem, o médio de documentação não exige nova revisão. Nenhuma foi feita.

## Teste de ponta a ponta (agente)

- **Desktop** (Windows, build release, configuração isolada, UI Automation; câmera só UDP nativa em `127.0.0.1:8557`, simulador ONVIF na porta 5000):
  - cadastro só com o IP pela porta 5000, com `/onvif1` e `/onvif2`;
  - vídeo com "Transporte: UDP" (2 conexões RTSP na primeira abertura, 1 ao reabrir);
  - "Falsa H.264" em TCP;
  - fabricante Yoosee no fim da lista, com a dica;
  - senha errada: 1 conexão, sem reconexão;
  - reiniciar o app volta ao TCP primeiro; o `cameras.json` não guarda o transporte.
  - Não feito: queda e retorno com a câmera só UDP.
- **Celular** (Galaxy A56, build `e2e`, `uiautomator`): cadastro só com o IP, vídeo por UDP, câmera TCP em TCP, fabricante Yoosee, senha errada sem reconexão. Reabrir começando pelo UDP comprovado pelo teste instrumentado `cameraSoUdpReproduzPorUdpEReabrirComecaPorUdp`.
- **Instrumentados no celular:** `Media3EngineTest` 8 de 8, `ReservaUdpTest` 10 de 10 (duas rodadas).

## Medições

| Medição | Desktop | Celular | Meta |
| --- | --- | --- | --- |
| Primeira imagem com o TCP recusado (mediana) | 1,09 s (0,44 a 1,35) | 0,78 s (0,47 a 1,09) | 2 s |
| Reabrir pelo UDP lembrado | mediana 0,70 s | 0,91 s (1 abertura) | 2 s |
| Latência | 0,06 a 0,08 s | não medida | 1 s |

A latência no celular não foi medida (tarefa 4.3 aberta nesse subitem).

## CI local (`act`) e remoto

- **`act`:** `openspec`, `desktop-linux` (com os testes UDP reais contra o `mediamtx-udp`) e `android` verdes nos grupos que os tocam; `openspec` verde no topo.
  - `desktop-windows` e `android-device` não rodam no `act` (runner Windows e emulador) e ficam cobertos pelo CI remoto.
- **CI remoto:** verde em todos os jobs (`android`, `android-device`, `desktop-linux`, `desktop-windows`, `openspec`) nos heads de #32 a #35.

## Não verificado

- Latência no celular.
- UDP pela rede e firewall do Windows no desktop (a câmera estava em `127.0.0.1`).
- Queda e retorno com a câmera só UDP.
- Uma câmera Yoosee real: caminhos, porta e senha vêm de fontes da comunidade e estão marcados assim no README.

## Teste do usuário (2026-11-30)

- **Desktop:** pacote release do head `03526e3`, roteiro `test-camera/roteiro.md`, seção 10.
- **Celular:** build `e2e` do mesmo código, roteiro `test-camera/roteiro-android.md`, seção 5a.
- **Resultado:** o usuário testou e não encontrou problemas.

## Head revisado

- Head: `03526e3191ea6a06deaeb8bd9ff29462ee5c3da6` (tree `44406b750f9986baa4ff7af96a13652554986a67`).
- Depois dele entra só este `review.md`.

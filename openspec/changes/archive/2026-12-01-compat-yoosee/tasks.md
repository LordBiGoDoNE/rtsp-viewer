# Tasks

Issue: [#31](https://github.com/LordBiGoDoNE/rtsp-viewer/issues/31).
Épica: `epic/compat-yoosee`. Spec formalizada em 2026-11-27.
Implementação autorizada em 2026-11-27 (grupos 1–4). Teste local pelo usuário:
sim. Merges dependem da aprovação do pacote final.

## Como os grupos andam

- **Cadeia:** os grupos formam uma cadeia, e cada um parte da branch do
  anterior. Os grupos 1 e 2 mexem nas mesmas telas do desktop (dicas e
  "Informações"), e o fechamento precisa de todos.
- **Antes de cada PR:**
  - testes do projeto;
  - CI local via `act` (jobs `desktop-linux`, `android` e `openspec`; o
    `desktop-windows` e o `android-device` não rodam no `act`);
  - revisão por grupo (`group-reviewer`).
- **Áreas críticas:**
  - entrada de rede não confiável (grupos 2 e 3);
  - concorrência (reserva dentro da sessão do player, grupos 2 e 3);
  - CI (grupos 2 e 3).
- **Sem câmera real:** o usuário ainda não tem uma Yoosee. Tudo é validado com
  a câmera falsa só UDP e com o simulador ONVIF na porta 5000. O teste com
  uma Yoosee real fica registrado como não verificado.

## 1. Yoosee e porta 5000 (`task/compat-yoosee/fabricante`, base: épica)

- [x] 1.1 `Vendor::Yoosee` no `core` do desktop e `Vendor.Yoosee` no `core`
  do Android (D1): rótulo, `/onvif1` e `/onvif2`, porta 554 ou a digitada.
  Os testes repetem os casos nos dois núcleos.
- [x] 1.2 Porta 5000 em `DEFAULT_PORTS` no `onvif` do desktop e do Android
  (D2), com teste de integração: simulador na porta 5000 encontrado só com o
  IP, sem aumentar o prazo da consulta.
- [x] 1.3 Escolha de fabricante com "Yoosee" no fim da lista e dica da senha
  da Yoosee nas telas de busca e de escolha de fabricante (Slint e Compose).
  Testes de UI dos dois apps.
- [x] 1.4 `design/telas.md`: lista de fabricantes e dica da Yoosee.

## 2. Câmera falsa só UDP e reserva UDP no desktop (`task/compat-yoosee/udp-desktop`, base: grupo 1)

- [x] 2.1 `test-camera/compose.yaml` (D5):
  - serviço `mediamtx-udp` em `:8556`, com `rtspTransports: [udp]` e RTP/RTCP
    em `8010`/`8011`;
  - caminhos `onvif1` e `onvif2` publicados por `ffmpeg`;
  - usuário `admin`, senha fictícia `yoosee123`;
  - `test-camera/README.md` atualizado.
- [x] 2.2 Reserva UDP no `media` (D3):
  - decisão pura `should_try_udp` sobre o erro e a fase da tentativa, com
    testes unitários de cada caso, inclusive autenticação, 404, sem vídeo,
    codec e porta fechada;
  - reabertura por UDP na mesma sessão;
  - 5 s sem pacotes depois do `PLAY`;
  - opções UDP de baixa latência.
- [x] 2.3 Memória do transporte por câmera, em memória e chaveada pela URL
  sem credenciais. "Informações" mostra "Transporte: TCP/UDP". Teste de que o
  `cameras.json` não muda.
- [x] 2.4 Testes de integração contra a câmera falsa:
  - `/onvif1` só UDP abre por UDP;
  - `/h264` continua em TCP;
  - senha errada no só UDP dá erro de autenticação sem laço;
  - reabrir começa pelo transporte lembrado.
- [x] 2.5 CI: `desktop-linux` sobe o `mediamtx-udp` e roda os testes do 2.4.
  ADR 0002 com a reserva UDP e o aviso do firewall do Windows.

## 3. Reserva UDP no Android (`task/compat-yoosee/udp-android`, base: grupo 2)

- [x] 3.1 `shouldTryUdp` pura no `app/player`, com testes JVM dos mesmos casos
  do 2.2 (D4).
- [x] 3.2 `Media3Engine` e `PlayerController`:
  - nova fonte com `setForceUseRtpTcp(false)` na reserva;
  - 5 s sem dados depois do `PLAY`;
  - prazo do primeiro quadro contado a partir da tentativa que conectou;
  - sessões antigas ignoradas;
  - parar em até 1 s, também durante a reserva.
  - Testes JVM com motor falso e tempo virtual.
- [x] 3.3 Memória do transporte no `AppContainer` e linha "Transporte" em
  "Informações", com teste de UI.
- [x] 3.4 Testes instrumentados contra a câmera falsa só UDP:
  - [x] no celular (2026-11-29, SM-A566E: `ReservaUdpTest` e
    `Media3EngineTest` verdes, com o MediaMTX só UDP nativo e `udpVideo`);
  - [x] no emulador do `android-device`, se o UDP atravessar o NAT do emulador
    (D4); senão, só no celular, com a decisão registrada no design.
    Feito: o job `android-device` passou no PR #34 (head `ac4de27`) com
    `rtspUdpBase=rtsp://10.0.2.2:8556` e sem `udpVideo` (troca no 461 e senha
    errada sem troca); o vídeo por UDP fica exigido só no celular (D4).
  - O CI sobe o `mediamtx-udp`.
- [x] 3.5 ADR 0006 com a reserva UDP do Android.

## 4. Fechamento (`task/compat-yoosee/fechamento`, base: grupo 3)

- [x] 4.1 README:
  - Yoosee nas dicas de cadastro (porta 5000, `/onvif1`, usuário `admin`),
    marcada como não verificada numa câmera real;
  - reserva UDP e aviso do firewall do Windows;
  - fora do escopo: nuvem P2P da Yoosee.
- [x] 4.2 Roteiros `test-camera/roteiro.md` e `test-camera/roteiro-android.md`:
  seção "Yoosee", com a câmera falsa só UDP, o simulador na porta 5000 (com o
  comando) e, depois, uma Yoosee real.
- [ ] 4.3 Medições com a câmera falsa só UDP, no desktop e no celular:
  - primeira imagem, contando a tentativa TCP recusada;
  - latência.
  - Metas: 2 s e 1 s.
  - [x] no desktop (2026-11-29, build release, câmera só UDP nativa em
    `127.0.0.1`): primeira imagem 0,44 a 1,35 s com a tentativa TCP
    recusada, 0,45 a 1,20 s ao reabrir pelo UDP lembrado; latência 0,06 a
    0,08 s (README, "Medições (Yoosee e reserva UDP, 2026-11-29)");
  - [ ] no celular (2026-11-29, Galaxy A56, build `e2e`): primeira imagem
    0,47 a 1,09 s com a tentativa TCP recusada (8 aberturas) e 0,91 s ao
    reabrir (1 abertura). Falta a latência: o usuário voltou a usar o
    celular antes dessa etapa.
- [x] 4.4 Ponta a ponta do agente no desktop e no celular (ressalva no
  subitem do celular):
  - cadastro só com o IP (porta 5000);
  - fabricante Yoosee;
  - vídeo por UDP;
  - câmeras atuais ainda em TCP.
  - [x] no desktop (2026-11-29, UI Automation, configuração isolada): só o
    IP achou o ONVIF na porta 5000 e cadastrou `/onvif1` e `/onvif2`;
    "Yoosee" no fim da lista de fabricantes, com a dica, montou `/onvif1`;
    vídeo com "Transporte: UDP" (2 conexões RTSP na primeira abertura, 1 ao
    reabrir); `/h264` com "Transporte: TCP"; senha errada deu "Usuário ou
    senha inválidos." com 1 conexão e sem reconectar, também com o app
    recém-aberto; depois de reiniciar o app, de novo TCP e depois UDP, sem
    transporte no `cameras.json`;
  - [x] no celular (2026-11-29, Galaxy A56, build `e2e`, `uiautomator`):
    só o IP do PC achou o ONVIF na porta 5000 e cadastrou `/onvif1`;
    "Yoosee" no fim da lista de fabricantes, com a dica, montou `/onvif1`;
    vídeo com "Transporte: UDP", também ao reabrir; `/h264` com
    "Transporte: TCP"; senha errada deu "Usuário ou senha inválidos." sem
    reconectar em 8 s. Não comprovado pela automação: que a reabertura
    começa pelo UDP (a contagem de conexões pelo lado do celular só entrou
    depois). No celular, isso está coberto só pelo teste instrumentado
    `cameraSoUdpReproduzPorUdpEReabrirComecaPorUdp` (tarefa 3.4).

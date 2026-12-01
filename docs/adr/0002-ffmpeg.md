# ADR 0002: FFmpeg no desktop

- Estado: aceito
- Data: 2026-11-24

## Contexto

O desktop precisa abrir RTSP, decodificar H.264/H.265 (com hardware quando
houver) e, em specs futuras, gravar por remux. O FFmpeg cobre tudo isso. Falta
decidir o binding Rust, de onde vêm as bibliotecas e a licença.

## Decisão

### Binding: `ffmpeg-next` 9.1

Critério (design D3 da spec `mvp-desktop-rtsp`): suportar as versões de FFmpeg
dos dois sistemas e ter manutenção ativa. Situação em 2026-11-24:

| Crate | Versão | FFmpeg suportado | Último commit |
| --- | --- | --- | --- |
| `ffmpeg-next` | 9.1.0 | 3.4 em diante (detecção no build) | 2026-11-16 |
| `ffmpeg-the-third` | 6.0.0+ffmpeg-9.0 | 5.1 a 9.0 | 2026-08-09 |

Os dois atendem às versões necessárias (6.1 no Ubuntu 24.04, 8.1 no Windows).
`ffmpeg-next` foi escolhido pela manutenção mais recente e pela base de uso
maior. Ele se declara "em modo de manutenção", o que basta para o uso aqui
(API estável de demux, decode e swscale). Se deixar de acompanhar o FFmpeg,
a troca pelo fork tem API base equivalente.

Features usadas: `codec`, `format`, `software-scaling` (sem `device`, `filter`
nem `software-resampling`), para ligar só as bibliotecas necessárias.

### Origem das bibliotecas

- **Windows:** build LGPL compartilhado do BtbN/FFmpeg-Builds, versão e
  SHA-256 fixados em `scripts/fetch-ffmpeg.ps1`
  (`ffmpeg-n8.1.3-27-g8dca1586f4-win64-lgpl-shared-8.1.zip`, release
  `autobuild-2026-10-31-12-59`). Vai para `third_party/ffmpeg/` (fora do git).
  Fixa-se sempre o **último autobuild de um mês**: pela política de retenção
  do BtbN (README do repositório, conferido em 2026-11-24), o último build de
  cada mês fica publicado por dois anos, e os builds diários só pelos últimos
  14 dias. Um build diário fixado quebraria o download (404) em cerca de duas
  semanas, mesmo com o hash fixo.
  O pacote leva só as DLLs usadas.
- **Linux:** pacotes do sistema (`libavcodec-dev`, `libavformat-dev`,
  `libavutil-dev`, `libswscale-dev`). O `.deb` declara as dependências de
  runtime.
- **Bindings:** gerados no build pelo `bindgen`, que exige `libclang` (LLVM no
  Windows, `libclang-dev` no Linux).

### Licença

Somente builds **LGPL** (sem `--enable-gpl` nem `--enable-nonfree`), com
**ligação dinâmica**. O app não modifica o FFmpeg. O pacote inclui o aviso de
licença do FFmpeg.

## Consequências

- Atualizar o FFmpeg do Windows exige alterar versão e hash no script e neste
  ADR.
- Risco de disponibilidade: o build fixado some dois anos depois do mês de
  publicação (ou antes, se o BtbN mudar a política). O cache do CI
  (`third_party/ffmpeg`, chave pelo hash do script) só adia a falha. Quando o
  download falhar, o script interrompe o build e indica o procedimento:
  escolher o autobuild de fim de mês mais recente, copiar nome e SHA-256 do
  `checksums.sha256` da release para o script e registrar a troca aqui.
  Atualizar periodicamente (pelo menos uma vez por ano) evita a quebra.
- Recomendação não adotada (exige autorização do usuário): espelhar o pacote
  fixado numa release própria do repositório, eliminando a dependência da
  retenção do BtbN.
- O build LGPL do BtbN traz todos os codecs; o tamanho do pacote é medido no
  grupo 5 da spec. Se passar de 30 MB compactado, abre-se issue para um build
  mínimo próprio (spec separada).
- No Linux o app usa o FFmpeg da distribuição; versões diferentes são cobertas
  pela detecção de versão do binding.

## Adendo 2026-11-28: reserva UDP (spec `compat-yoosee`)

### Contexto

Câmeras baratas, como as Yoosee, às vezes recusam o RTP intercalado no TCP,
que o player usa desde o MVP. O usuário não deve precisar escolher o
transporte.

### Decisão

- **Abertura em duas etapas:** o player abre com `initial_pause=1`, o que faz
  conexão, `DESCRIBE` e `SETUP`; depois pede o `PLAY` (`av_read_play`) e só então
  lê os primeiros pacotes (`avformat_find_stream_info`). O `ffmpeg-next` não
  expõe essa sequência; ela fica em `crates/media/src/open.rs`, junto do
  `unsafe` do hardware (`hw.rs`). Separar as etapas diz em que fase uma falha
  aconteceu.
- **TCP primeiro.** Falha de transporte antes do primeiro pacote de vídeo
  reabre na hora, uma vez, pelo outro transporte. Conta como falha de transporte:
  - no `SETUP`, status RTSP que não seja 401, 403 ou 404 (o 461 chega como
    `EPROTONOSUPPORT`) ou a conexão fechada pela câmera;
  - depois do `PLAY`, nenhum pacote de vídeo em 5 s (prazo no callback de
    interrupção) ou a conexão perdida. O prazo vale só enquanto nenhum pacote
    de vídeo chegou: o callback confere o `AVSTREAM_EVENT_FLAG_NEW_PACKETS` dos
    streams de vídeo, inclusive durante o `avformat_find_stream_info`, que
    passa de 5 s em câmeras de poucos quadros por segundo sem taxa de quadros
    no SDP nem no SPS. Câmera lenta não é câmera sem pacotes.
- **Sem reserva:** autenticação, caminho inexistente, sem vídeo, codec não
  suportado e falha de conexão TCP. O RTSP usa TCP nos dois transportes, então
  o UDP não ajuda quando a porta não responde.
- **Opções UDP:** as de baixa latência, mais `reorder_queue_size=128`,
  `max_delay=100000` (100 ms) e `buffer_size` de 2 MiB. As portas locais seguem
  o padrão do FFmpeg, que manda pacotes de "furo" do NAT a partir delas.
- **Memória:** o transporte que deu o primeiro quadro fica num mapa do
  `FfmpegPlayer`, chaveado pela URL sem credenciais, durante a vida do
  processo. Nada vai para disco.
- **Informação:** `StreamInfo` ganha `transport`, e "Informações" mostra
  "Transporte: TCP" ou "Transporte: UDP". A escolha continua no adaptador; o
  `core` só carrega o dado.

### Consequências

- **Firewall do Windows:** na primeira conexão UDP, o Windows pode perguntar se
  libera o `rtsp-viewer.exe`. Negado, o RTP não chega: a falta de pacotes
  (`Failure::NoPackets`) vira `StreamError::Unreachable`, que é retentável, e
  o player fica em "Reconectando (tentativa N)…", repetindo TCP e UDP a cada
  tentativa, sem mostrar erro. O app não instala regra de firewall; o
  `README.md` do projeto explica isso ao usuário.
- **Limite conhecido no `SETUP` sem resposta:** como a fase `Setup` junta
  conexão, `DESCRIBE` e `SETUP`, um `ETIMEDOUT` nela é tratado como falha de
  conexão e não troca de transporte. Uma câmera que responde ao `DESCRIBE` e
  fica em silêncio no `SETUP` por TCP cai na reconexão normal, sem tentar o
  UDP. No Android, o mesmo caso troca pela espera de dados (ADR 0006). Nenhum
  cenário da spec cobre esse silêncio; separar o `DESCRIBE` esbarra no mesmo
  limite do item abaixo.
- **Imprecisão aceita no `SETUP`:** a fase `Setup` cobre conexão, `DESCRIBE` e
  `SETUP`, porque o `avformat_open_input` faz os três. Um 400, outro 4xx, 5xx
  ou resposta inválida no `DESCRIBE`, que não depende do transporte, também
  gera uma tentativa pelo outro transporte. Ela é inútil, mas limitada a uma
  por abertura e rápida; separar o `DESCRIBE` exigiria reimplementar o
  cliente RTSP do FFmpeg.
- **Custo para quem funciona por TCP:** nenhum. A reserva só entra depois de
  uma falha, e o `PLAY` separado não acrescenta ida e volta na rede.
- **Custo para câmeras só UDP:** a primeira abertura paga a recusa do TCP, que
  é rápida no caso do 461. No caso "aceita TCP e não manda nada", paga os 5 s.
  As aberturas seguintes, com o app aberto, começam pelo UDP.
- **Câmera falsa:** o `mediamtx-udp` (`test-camera/`) recusa o TCP com 461. No
  Docker Desktop do Windows, o RTP por UDP não volta do contêiner para o host,
  então os testes UDP rodam no CI Linux e no `act`; no Windows, usam o
  MediaMTX nativo (`test-camera/mediamtx-udp-windows.yml`) com
  `RTSP_TEST_UDP_BASE=rtsp://127.0.0.1:8557`, como explica o `README.md`. Os casos que o MediaMTX não imita (aceitar o
  `PLAY` por TCP e não mandar nada, fechar no `SETUP`) têm um servidor RTSP
  falso nos testes do `player`.


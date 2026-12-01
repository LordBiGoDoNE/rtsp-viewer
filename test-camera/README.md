# Câmera falsa

Servidor RTSP local para testes, CI e teste de ponta a ponta. Não usa nenhuma
câmera real.

## Subir e parar

```powershell
docker compose -f test-camera/compose.yaml up -d
docker compose -f test-camera/compose.yaml down
```

## Caminhos

| URL | Vídeo | Autenticação |
| --- | --- | --- |
| `rtsp://localhost:8554/h264` | H.264 1280x720, 25 fps, relógio | nenhuma |
| `rtsp://localhost:8554/h265` | H.265 1280x720, 25 fps, relógio | nenhuma |
| `rtsp://localhost:8554/auth` | H.264 640x360, 15 fps | usuário `teste`, senha `teste123` (fictícios) |
| `rtsp://localhost:8554/queda` | H.264 640x360, 15 fps | nenhuma; usado pelo teste de queda e retorno |

### Câmera só UDP (imita uma Yoosee)

O serviço `mediamtx-udp` responde 461 "Unsupported Transport" ao `SETUP` por
TCP e entrega o vídeo só por RTP sobre UDP, como algumas câmeras Yoosee.
Credenciais fictícias: usuário `admin`, senha `yoosee123`.

| URL | Vídeo |
| --- | --- |
| `rtsp://localhost:8556/onvif1` | H.264 1280x720, 25 fps, relógio |
| `rtsp://localhost:8556/onvif2` | H.264 640x360, 15 fps |

Portas: RTSP `8556` (TCP), RTP `8010` e RTCP `8011` (UDP).

**Limitação no Windows:** com o Docker Desktop, o MediaMTX enxerga o cliente
pelo gateway interno da rede do Docker e manda o RTP para lá, de onde ele não
volta para o Windows. O vídeo por UDP chega a clientes que rodam num
contêiner na rede do host do Docker, como no `act`, ou no Linux, como no CI.
No Windows e no celular, o teste com vídeo por UDP usa o MediaMTX rodando
direto no Windows, com a mesma câmera em `:8557` (RTP/RTCP em `8012`/`8013`),
puxando o vídeo da câmera do Docker:

```powershell
./scripts/fetch-mediamtx.ps1      # uma vez; versão e SHA-256 fixos, fora do git
third_party\mediamtx\mediamtx.exe test-camera\mediamtx-udp-windows.yml
```

Passo a passo em `roteiro.md` (seção 10) e `roteiro-android.md` (seção 5a).

Os testes do player usam a câmera só UDP quando `RTSP_TEST_UDP_BASE` está
definida, por exemplo `rtsp://localhost:8556`.

O relógio no canto superior esquerdo mostra a hora **UTC** com milissegundos no
momento em que o quadro foi gerado. Para medir latência, compare com a hora UTC
do sistema no mesmo instante (por exemplo, numa captura de tela que mostre os
dois).

## Simular queda da câmera

```powershell
docker compose -f test-camera/compose.yaml stop pub-h264
docker compose -f test-camera/compose.yaml start pub-h264
```

## Conferir sem o app

```powershell
ffprobe -rtsp_transport tcp rtsp://localhost:8554/h264
```

A câmera só UDP recusa o TCP:

```powershell
ffprobe -rtsp_transport tcp rtsp://admin:yoosee123@localhost:8556/onvif1
```

O `ffprobe` mostra `method SETUP failed: 461 (Unsupported Transport)`.

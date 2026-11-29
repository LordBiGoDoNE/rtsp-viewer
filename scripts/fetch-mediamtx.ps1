<#
.SYNOPSIS
  Baixa o MediaMTX para Windows x64, com versão e SHA-256 fixos, para a câmera
  falsa só UDP rodando direto no Windows (test-camera/mediamtx-udp-windows.yml).

.DESCRIPTION
  Só para testes. No Docker Desktop, o RTP por UDP da câmera falsa vai para o
  gateway interno da rede do Docker e não chega ao app do Windows nem ao
  celular; o MediaMTX nativo entrega o UDP direto.

  Destino: third_party/mediamtx/ (ignorado no git), com mediamtx.exe. Não faz
  nada se a versão fixada já estiver instalada. Falha se o hash não bater.
  Mesma versão da imagem Docker usada em test-camera/compose.yaml.

  Depois, com a câmera falsa do Docker no ar:
    third_party\mediamtx\mediamtx.exe test-camera\mediamtx-udp-windows.yml
#>
[CmdletBinding()]
param()

$ErrorActionPreference = 'Stop'

# Versão e hash do checksums.sha256 da release oficial (bluenviron/mediamtx).
$Version = 'v1.21.4'
$Asset   = "mediamtx_${Version}_windows_amd64.zip"
$Sha256  = '835645b2700ffce4d2b6cb04bfa0aadce95335da6dfc0d7c2114e6da585734f8'
$Url     = "https://github.com/bluenviron/mediamtx/releases/download/$Version/$Asset"

$Root   = Split-Path -Parent $PSScriptRoot
$Dest   = Join-Path $Root 'third_party/mediamtx'
$Marker = Join-Path $Dest '.versao'

if ((Test-Path $Marker) -and ((Get-Content $Marker -Raw).Trim() -eq $Asset)) {
    Write-Host "MediaMTX já instalado em $Dest ($Asset)."
    return
}

$Tmp = Join-Path ([IO.Path]::GetTempPath()) ("mediamtx-" + [guid]::NewGuid())
New-Item -ItemType Directory -Path $Tmp | Out-Null
try {
    $Zip = Join-Path $Tmp $Asset
    Write-Host "Baixando $Url"
    Invoke-WebRequest -Uri $Url -OutFile $Zip -UseBasicParsing

    $Hash = (Get-FileHash -Algorithm SHA256 $Zip).Hash.ToLowerInvariant()
    if ($Hash -ne $Sha256) {
        throw "SHA-256 inesperado para ${Asset}: $Hash (esperado $Sha256)"
    }

    $Out = Join-Path $Tmp 'out'
    Expand-Archive -Path $Zip -DestinationPath $Out
    if (-not (Test-Path (Join-Path $Out 'mediamtx.exe'))) {
        throw "Pacote do MediaMTX sem mediamtx.exe"
    }

    New-Item -ItemType Directory -Force $Dest | Out-Null
    Copy-Item (Join-Path $Out 'mediamtx.exe') $Dest -Force
    Copy-Item (Join-Path $Out 'LICENSE') (Join-Path $Dest 'LICENSE') -Force
    Set-Content -Path $Marker -Value $Asset -NoNewline
    Write-Host "MediaMTX instalado em $Dest"
}
finally {
    Remove-Item -Recurse -Force $Tmp -ErrorAction SilentlyContinue
}

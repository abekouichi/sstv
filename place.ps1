# place.ps1 - ダウンロードしたファイルを、プロジェクトの正しい場所へコピーする
# 使い方: このファイルをプロジェクトのルート(Cargo.toml のあるフォルダ)に置いて、
#         PowerShell で  .\place.ps1  を実行する。
#   -Source  ダウンロード先(既定: ~\Downloads)
#   -Project プロジェクトのフォルダ(既定: このスクリプトのあるフォルダ)
param(
    [string]$Project = $(if ($PSScriptRoot) { $PSScriptRoot } else { (Get-Location).Path }),
    [string]$Source  = (Join-Path $env:USERPROFILE 'Downloads')
)

# ファイル名 -> プロジェクト内の置き場所
$map = [ordered]@{
    'stream.rs'      = 'sstv-core\src'
    'demod.rs'       = 'sstv-core\src'
    'denoise.rs'     = 'sstv-core\src'
    'lib.rs'         = 'sstv-core\src'
    'dsp.rs'         = 'sstv-core\src'
    'encoder.rs'     = 'sstv-core\src'
    'noise.rs'       = 'sstv-core\tests'
    'dsp_effect.rs'  = 'sstv-core\tests'
    'sweep_parts.rs' = 'sstv-core\tests'
    'noise_bench.rs' = 'sstv-core\examples'
    'session.rs'     = 'sstv-app\src'
    'main.rs'        = 'sstv-app\src'
    'settings.rs'    = 'sstv-app\src'
    'savedlg.rs'     = 'sstv-app\src'
    'tx.rs'          = 'sstv-app\src'
    'main.slint'     = 'sstv-app\ui'
    'guide.html'     = 'guide'
    'sstv.desktop'   = 'sstv-app\assets'
}

# もう要らないファイル(削除)
$remove = @('sstv-app\src\callsign.rs')

if (-not (Test-Path (Join-Path $Project 'Cargo.toml'))) {
    Write-Host "Cargo.toml が見つかりません: $Project" -ForegroundColor Red
    exit 1
}

$placed = 0
foreach ($name in $map.Keys) {
    $base = [IO.Path]::GetFileNameWithoutExtension($name)
    $ext  = [IO.Path]::GetExtension($name)
    # ブラウザが付ける「name (1).ext」も拾い、いちばん新しいものを使う
    $pattern = '^' + [regex]::Escape($base) + '( \(\d+\))?' + [regex]::Escape($ext) + '$'
    $file = Get-ChildItem -Path $Source -File -ErrorAction SilentlyContinue |
        Where-Object { $_.Name -match $pattern } |
        Sort-Object LastWriteTime -Descending | Select-Object -First 1
    if (-not $file) { continue }

    $destDir = Join-Path $Project $map[$name]
    New-Item -ItemType Directory -Force -Path $destDir | Out-Null
    Copy-Item -LiteralPath $file.FullName -Destination (Join-Path $destDir $name) -Force
    Write-Host ("配置: {0,-16} -> {1}" -f $name, $map[$name]) -ForegroundColor Green
    $placed++
}

foreach ($r in $remove) {
    $p = Join-Path $Project $r
    if (Test-Path $p) {
        Remove-Item -LiteralPath $p -Force
        Write-Host "削除: $r" -ForegroundColor Yellow
    }
}

if ($placed -eq 0) {
    Write-Host "対象のファイルが $Source に見つかりませんでした。" -ForegroundColor Red
} else {
    Write-Host "$placed 個のファイルを配置しました。" -ForegroundColor Cyan
}

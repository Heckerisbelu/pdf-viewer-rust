# Builds dist\windows\PDFViewer\ and dist\windows\PDFViewer-windows-x64.zip.
# Works in Windows PowerShell 5.1 and PowerShell 7.
$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot
$pdfium = Join-Path $root 'vendor\pdfium\win-x64'
$dist = Join-Path $root 'dist\windows'
$app = Join-Path $dist 'PDFViewer'
$zip = Join-Path $dist 'PDFViewer-windows-x64.zip'

& (Join-Path $PSScriptRoot 'fetch-pdfium.ps1')

# Error messages name source files. Keep the folders and user name of this PC out of them.
$cargoHome = if ($env:CARGO_HOME) { $env:CARGO_HOME } else { Join-Path $env:USERPROFILE '.cargo' }
$oldFlags = $env:CARGO_ENCODED_RUSTFLAGS
$env:CARGO_ENCODED_RUSTFLAGS = @(
    '-Ctarget-feature=+crt-static' # as in .cargo/config.toml, which this replaces
    "--remap-path-prefix=$cargoHome=cargo"
    "--remap-path-prefix=$root=PDFViewer"
) -join [char]0x1f

Push-Location $root
try {
    # cargo writes progress to stderr, which 5.1 would otherwise treat as an error.
    $ErrorActionPreference = 'Continue'
    & cargo build --release --locked --package pdf-viewer-rust
    $code = $LASTEXITCODE
    $ErrorActionPreference = 'Stop'
    if ($code -ne 0) { throw "cargo build failed with exit code $code" }
} finally {
    Pop-Location
    $env:CARGO_ENCODED_RUSTFLAGS = $oldFlags
}

$target = if ($env:CARGO_TARGET_DIR) { $env:CARGO_TARGET_DIR } else { Join-Path $root 'target' }
# Deleting the folder of an open app would stop half way.
$exe = Join-Path $app 'PDFViewer.exe'
if (Get-Process PDFViewer -ErrorAction SilentlyContinue | Where-Object { $_.Path -eq $exe }) {
    throw 'PDFViewer is open. Save your work, close it, then run this again.'
}
if (Test-Path $app) { Remove-Item -Recurse -Force $app }
New-Item -ItemType Directory -Force (Join-Path $app 'licenses\pdfium') | Out-Null
Copy-Item (Join-Path $target 'release\PDFViewer.exe') (Join-Path $app 'PDFViewer.exe')
Copy-Item (Join-Path $pdfium 'bin\pdfium.dll') $app
Copy-Item (Join-Path $pdfium 'LICENSE') (Join-Path $app 'licenses\pdfium-binaries.txt')
Copy-Item (Join-Path $root 'assets\rust-libraries.txt') (Join-Path $app 'licenses')
Copy-Item (Join-Path $pdfium 'licenses\*') (Join-Path $app 'licenses\pdfium')

if (Test-Path $zip) { Remove-Item -Force $zip }
Compress-Archive -Path $app -DestinationPath $zip
Write-Host "Built $app"
Write-Host "Built $zip"

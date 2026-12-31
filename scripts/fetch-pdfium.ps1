# Downloads the pinned PDFium build for Windows x64 into vendor/pdfium/win-x64.
$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'
[Net.ServicePointManager]::SecurityProtocol = [Net.SecurityProtocolType]::Tls12

$release = 'chromium%2F8244'
$sha256 = '10b05c6add7e0cdc5d675321b794215356c3ec48bff410c673d62a83538b798b'
$url = "https://github.com/bblanchon/pdfium-binaries/releases/download/$release/pdfium-win-x64.tgz"

$root = Split-Path -Parent $PSScriptRoot
$dest = Join-Path $root 'vendor\pdfium\win-x64'
$versionFile = Join-Path $dest 'VERSION'
if ((Test-Path (Join-Path $dest 'bin\pdfium.dll')) -and (Test-Path $versionFile) -and
    (Select-String -Path $versionFile -Pattern '^BUILD=8244\s*$' -Quiet)) {
    Write-Host 'PDFium 8244 for win-x64 is already present.'
    exit 0
}

New-Item -ItemType Directory -Force $dest | Out-Null
$archive = Join-Path ([IO.Path]::GetTempPath()) ('pdfium-' + [Guid]::NewGuid().ToString('N') + '.tgz')
try {
    Write-Host "Downloading $url"
    Invoke-WebRequest -UseBasicParsing -Uri $url -OutFile $archive
    $actual = (Get-FileHash -Algorithm SHA256 $archive).Hash
    if ($actual -ne $sha256) { throw "PDFium checksum mismatch: expected $sha256, got $actual" }
    # Windows' own tar (bsdtar) understands drive letters; Git's GNU tar does not.
    & "$env:SystemRoot\System32\tar.exe" -xzf $archive -C $dest
    if ($LASTEXITCODE -ne 0) { throw 'Could not unpack PDFium.' }
} finally {
    Remove-Item $archive -ErrorAction SilentlyContinue
}
Write-Host "PDFium 8244 is in $dest"

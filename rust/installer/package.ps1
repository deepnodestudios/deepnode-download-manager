# Kurulum dosyasını üretir: rust/installer/package.ps1 [-NoSign] [-Test]
#   -Test: ayrı ad ve kimlikle, kurulu uygulamaya dokunmayan deneme paketi
param([switch]$NoSign, [switch]$Test)
$ErrorActionPreference = 'Stop'
$here = $PSScriptRoot
$rust = Split-Path $here
$root = Split-Path $rust
$out = Join-Path $root 'dist_rust'
$version = [regex]::Match((Get-Content "$rust/Cargo.toml" -Raw), 'version = "([\d.]+)"').Groups[1].Value
$thumbprint = if ($env:DEEPNODE_SIGNING_THUMBPRINT) { $env:DEEPNODE_SIGNING_THUMBPRINT } else { '548A57C15C1AAAACAC7EDE40AE73042D42295EC9' }

$makensis = @("$env:LOCALAPPDATA/tauri/NSIS/makensis.exe", "${env:ProgramFiles(x86)}/NSIS/makensis.exe") |
    Where-Object { Test-Path $_ } | Select-Object -First 1
if (-not $makensis) { throw 'makensis.exe bulunamadı (NSIS 3 gerekli).' }

function Sign($file) {
    if ($NoSign) { return }
    $tool = Get-Item 'C:/Program Files (x86)/Windows Kits/10/bin/*/x64/signtool.exe' |
        Sort-Object FullName -Descending | Select-Object -First 1
    if (-not $tool) { throw 'signtool.exe bulunamadı.' }
    # Zaman damgası sunucusu ya da yeni dosyayı tarayan antivirüs bir an engelleyebilir
    foreach ($try in 1..4) {
        & $tool sign /q /fd SHA256 /sha1 $thumbprint /s My /tr http://timestamp.digicert.com /td SHA256 $file
        if (-not $LASTEXITCODE) { return }
        Start-Sleep -Seconds (3 * $try)
    }
    throw "İmzalanamadı: $file"
}

cargo build --release -p ddm --manifest-path "$rust/Cargo.toml"
if ($LASTEXITCODE) { throw 'Derleme başarısız.' }
New-Item -ItemType Directory -Force $out | Out-Null
$binary = Join-Path $out 'ddm.exe'
Copy-Item "$rust/target/release/ddm.exe" $binary -Force
Sign $binary

# Eklentinin depodaki dosyaları: kurulum da kaldırma da aynı listeyi kullanır
$extension = git -C $root ls-files browser-extension | ForEach-Object { $_ -replace '/', '\' }
$folders = $extension | ForEach-Object { for ($d = Split-Path $_; $d; $d = Split-Path $d) { $d } } | Sort-Object -Unique
$lines = @('!macro InstallExtension')
foreach ($folder in $folders) {
    $lines += "  SetOutPath `"`$INSTDIR\$folder`""
    $lines += $extension | Where-Object { (Split-Path $_) -eq $folder } | ForEach-Object { "  File `"$root\$_`"" }
}
$lines += '!macroend', '!macro RemoveExtension'
$lines += $extension | ForEach-Object { "  Delete `"`$INSTDIR\$_`"" }
$lines += $folders | Sort-Object Length -Descending | ForEach-Object { "  RMDir `"`$INSTDIR\$_`"" }
$lines += '!macroend'
$files = Join-Path $out 'files.nsh'
$lines | Set-Content $files -Encoding utf8BOM

$setup = Join-Path $out "DeepNode Download Manager Setup $version.exe"
$define = @("/DVERSION=$version", "/DBINARY=$binary", "/DFILES=$files")
if ($Test) {
    $setup = Join-Path $out 'test-setup.exe'
    $define += '/DTEST', '/DNAME=DDM Kurulum Testi', '/DGUID=ddm-kurulum-testi'
}
& $makensis /V2 /INPUTCHARSET UTF8 @define "/DOUT=$setup" "$here/installer.nsi"
if ($LASTEXITCODE) { throw 'Kurulum dosyası üretilemedi.' }
Sign $setup

if (-not $Test) {
    $hash = (Get-FileHash $setup -Algorithm SHA256).Hash.ToLower()
    "$hash  $(Split-Path $setup -Leaf)" | Set-Content (Join-Path $out 'SHA256SUMS.txt') -Encoding ascii
}
Get-Item $setup | Select-Object Name, @{ n = 'MB'; e = { [math]::Round($_.Length / 1MB, 1) } }

# Gerçek Electron sürümünü kurar, üstüne yenisini eski uygulamanın yaptığı gibi ("/S --force-run")
# çalıştırır ve sonucu denetler. Kurulu DDM'yi kapatıp değiştirdiği için yalnız CI'da çalışır.
param(
    [Parameter(Mandatory)] [string] $Old,
    [Parameter(Mandatory)] [string] $New,
    # Arada kurulan sürüm: kullanıcı 1.7.1'den buna, bundan da yenisine geçer
    [string] $Between,
    [Parameter(Mandatory)] [ValidateSet('user', 'machine')] [string] $Scope
)
$ErrorActionPreference = 'Stop'
if (-not $env:GITHUB_ACTIONS) { throw 'Yalnız GitHub Actions üzerinde çalışır.' }

$name = 'DeepNode Download Manager'
$guid = 'd22f7d02-537b-5962-8a97-025122464fad'
$machine = $Scope -eq 'machine'
$root = $machine ? 'HKLM:' : 'HKCU:'
$desktop = [Environment]::GetFolderPath($machine ? 'CommonDesktopDirectory' : 'DesktopDirectory')
$menu = [Environment]::GetFolderPath($machine ? 'CommonPrograms' : 'Programs')
$failed = 0

function Test-That([string] $what, [bool] $ok, $detail = '') {
    if (-not $ok) { $script:failed++ }
    Write-Host ("{0} {1} {2}" -f ($ok ? '  ok  ' : ' FAIL '), $what, $detail)
}
function Invoke-Setup([string] $file, [string[]] $options, [int] $seconds) {
    $watch = [Diagnostics.Stopwatch]::StartNew()
    $process = Start-Process $file -ArgumentList $options -PassThru
    if (-not $process.WaitForExit($seconds * 1000)) { throw "$file $seconds saniyede bitmedi" }
    Write-Host ("{0} {1}: kod {2}, {3:n0} sn" -f (Split-Path $file -Leaf), ($options -join ' '), $process.ExitCode, $watch.Elapsed.TotalSeconds)
}
function Get-Installed { (Get-ItemProperty "$root\Software\$guid" -ErrorAction SilentlyContinue).InstallLocation }
function Get-Handshake {
    try { (Invoke-RestMethod 'http://127.0.0.1:5000/api/handshake' -TimeoutSec 2).app } catch { '' }
}

Write-Host "== Eski sürüm ($Scope)"
Invoke-Setup $Old @('/S', ($machine ? '/allusers' : '/currentuser')) 240
$dir = Get-Installed
Test-That 'eski sürüm kuruldu' ([bool]$dir -and (Test-Path "$dir\resources\app\package.json")) $dir
$before = (Get-ChildItem $dir -Recurse -File).Count

# Güncelleme uygulama açıkken başlar
Start-Process "$dir\$name.exe"
foreach ($i in 1..30) { if (Get-Handshake) { break }; Start-Sleep 1 }
Write-Host "eski uygulama yanıtı: '$(Get-Handshake)'"
$data = Join-Path $HOME '.deepnode'
New-Item $data -ItemType Directory -Force | Out-Null
Set-Content "$data\isaret.txt" 'kalmali'

if ($Between) {
    Write-Host '== Aradaki sürüm'
    Invoke-Setup $Between @('/S', '--force-run') 300
    foreach ($i in 1..30) { if (Get-Handshake) { break }; Start-Sleep 1 }
    $middle = (Get-Item "$dir\$name.exe").VersionInfo.ProductVersion
    Test-That 'aradaki sürüm kuruldu ve çalışıyor' ($middle -like '2.*' -and (Get-Handshake) -eq 'deepnode') $middle
}

Write-Host '== Yeni sürüm'
Invoke-Setup $New @('/S', '--force-run') 300
$after = (Get-ChildItem $dir -Recurse -File).Count
$version = (Get-Item "$dir\$name.exe").VersionInfo.ProductVersion
$key = Get-ItemProperty "$root\Software\Microsoft\Windows\CurrentVersion\Uninstall\$guid" -ErrorAction SilentlyContinue
$other = $machine ? 'HKCU:' : 'HKLM:'
Test-That 'aynı klasörde kaldı' ((Get-Installed) -eq $dir) (Get-Installed)
$expected = (Get-Item $New).VersionInfo.ProductVersion.Trim()
Test-That 'program yeni sürüm' ($version -eq $expected -and $version -ne $middle) $version
Test-That 'Windows listesinde yeni sürüm' ($key.DisplayVersion -and $version.StartsWith($key.DisplayVersion)) $key.DisplayVersion
Test-That 'öbür kapsamda ikinci bir kurulum yok' (-not (Test-Path "$other\Software\$guid"))
Test-That 'eski dosyalar temizlendi' ($after -lt 80 -and -not (Test-Path "$dir\resources")) "$before -> $after dosya"
Test-That 'başlat menüsü kısayolu' (Test-Path "$menu\$name.lnk")
Test-That 'masaüstü kısayolu' (Test-Path "$desktop\$name.lnk")
Test-That 'indirme verileri duruyor' (Test-Path "$data\isaret.txt")

# Uygulamayı Gezgin açar; CI makinesinde Gezgin olmayabilir, bu yüzden elle de açılır
foreach ($i in 1..15) { if (Get-Handshake) { break }; Start-Sleep 1 }
Write-Host "kendiliğinden açıldı: $([bool](Get-Handshake))"
if (-not (Get-Handshake)) {
    Start-Process "$dir\$name.exe"
    foreach ($i in 1..30) { if (Get-Handshake) { break }; Start-Sleep 1 }
}
Test-That 'yeni uygulama çalışıyor' ((Get-Handshake) -eq 'deepnode') (Get-Handshake)

Write-Host '== Kaldırma'
Invoke-Setup "$dir\Uninstall $name.exe" @('/S') 120
foreach ($i in 1..40) { if (-not (Test-Path $dir)) { break }; Start-Sleep 1 }
# Klasör yokken Get-ChildItem -Recurse adı bütün üst klasörde arar (Program Files'ta dakikalar sürer)
$left = if (Test-Path $dir) { (Get-ChildItem $dir -Recurse -File | Select-Object -First 5 -ExpandProperty FullName) -join ', ' }
Test-That 'klasör kaldırıldı' (-not $left -and -not (Test-Path $dir)) $left
Test-That 'kısayollar kaldırıldı' (-not (Test-Path "$menu\$name.lnk") -and -not (Test-Path "$desktop\$name.lnk"))
Test-That 'indirme verileri yine duruyor' (Test-Path "$data\isaret.txt")

if ($failed) { throw "$failed denetim başarısız" }
Write-Host 'Hepsi geçti.'

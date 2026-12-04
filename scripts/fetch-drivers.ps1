# Télécharge les installeurs officiels des pilotes embarqués dans le setup (ViGEmBus, HidHide)
# et vérifie leur empreinte SHA-256 : un fichier modifié est refusé.
$ErrorActionPreference = 'Stop'
$dir = Join-Path $PSScriptRoot '..\src-tauri\drivers'
New-Item -ItemType Directory -Force $dir | Out-Null

$files = @(
    @{ Name = 'ViGEmBus_setup.exe'
       Url = 'https://github.com/nefarius/ViGEmBus/releases/download/v1.22.0/ViGEmBus_1.22.0_x64_x86_arm64.exe'
       Sha256 = '89220A7865076B342892F98865F3499FB7C4CFD673159E89D352C360FD014C6A' },
    @{ Name = 'HidHide_setup.exe'
       Url = 'https://github.com/nefarius/HidHide/releases/download/v1.5.230.0/HidHide_1.5.230_x64.exe'
       Sha256 = 'F4BBBCB82E6258641B887C74BC81C4C5F66E4AA811808DFC304347687B7605F6' }
)

foreach ($f in $files) {
    $out = Join-Path $dir $f.Name
    if ((Test-Path $out) -and (Get-FileHash $out -Algorithm SHA256).Hash -eq $f.Sha256) {
        Write-Host "$($f.Name) déjà présent"
        continue
    }
    Write-Host "Téléchargement de $($f.Name)..."
    Invoke-WebRequest $f.Url -OutFile $out -UseBasicParsing
    $hash = (Get-FileHash $out -Algorithm SHA256).Hash
    if ($hash -ne $f.Sha256) {
        Remove-Item $out
        throw "Empreinte inattendue pour $($f.Name) : $hash"
    }
}
Write-Host 'Pilotes prêts.'

# Crée le paquet Microsoft Store (.msix) à partir de transfert-fichier.exe.
#
#   .\packaging\msix\creer-msix.ps1 -Exe target\release\transfert-fichier.exe -Sortie transfert-fichier.msix
#
# L'identité vient de store.json (Partner Center) ; avec -Test, une identité de test
# est utilisée à la place (pour essayer le paquet sur ce PC, jamais pour le Store).
# Le paquet n'est pas signé : le Store le signe lui-même à la publication.
# Nécessite makeappx.exe (SDK Windows, présent sur les machines GitHub Actions).

param(
    [Parameter(Mandatory)] [string] $Exe,
    [Parameter(Mandatory)] [string] $Sortie,
    [switch] $Test
)
$ErrorActionPreference = 'Stop'
$ici = $PSScriptRoot
$racine = Resolve-Path (Join-Path $ici '..\..')

# Version : celle de Cargo.toml, sur quatre nombres (le Store exige 0 à la fin)
$version = (Select-String -Path (Join-Path $racine 'Cargo.toml') -Pattern '^version = "(.+)"').Matches[0].Groups[1].Value
$parts = @($version.Split('.') | ForEach-Object { [int]$_ })
while ($parts.Count -lt 3) { $parts += 0 }
$version4 = "$($parts[0]).$($parts[1]).$($parts[2]).0"

if ($Test) {
    $id = @{ nom = 'TransfertFichier.Test'; editeur = 'CN=TransfertFichier-Test'; editeur_affiche = 'Transfert Fichier (test)' }
} else {
    $id = Get-Content (Join-Path $ici 'store.json') -Raw -Encoding UTF8 | ConvertFrom-Json
    foreach ($k in 'nom', 'editeur', 'editeur_affiche') {
        if ([string]::IsNullOrWhiteSpace($id.$k)) {
            throw "store.json : « $k » est vide. Recopiez l'identité depuis Partner Center (Gestion des produits › Identité du produit)."
        }
    }
}

# Dossier du paquet : exécutable, logos, manifeste rempli
$dossier = Join-Path ([IO.Path]::GetTempPath()) ("msix-" + [guid]::NewGuid())
New-Item -ItemType Directory $dossier | Out-Null
try {
    Copy-Item $Exe (Join-Path $dossier 'transfert-fichier.exe')
    Copy-Item (Join-Path $ici 'Assets') (Join-Path $dossier 'Assets') -Recurse
    $esc = { param($t) [Security.SecurityElement]::Escape($t) }
    $manifeste = (Get-Content (Join-Path $ici 'AppxManifest.xml') -Raw -Encoding UTF8).
        Replace('{{NOM}}', (& $esc $id.nom)).
        Replace('{{EDITEUR}}', (& $esc $id.editeur)).
        Replace('{{EDITEUR_AFFICHE}}', (& $esc $id.editeur_affiche)).
        Replace('{{VERSION}}', $version4)
    [IO.File]::WriteAllText((Join-Path $dossier 'AppxManifest.xml'), $manifeste, (New-Object Text.UTF8Encoding $false))

    # Outils : ceux du dossier TF_SDK_BIN s'il est donné (paquet NuGet
    # Microsoft.Windows.SDK.BuildTools), sinon le SDK Windows installé le plus récent
    $outil = {
        param($nom)
        if ($env:TF_SDK_BIN -and (Test-Path (Join-Path $env:TF_SDK_BIN $nom))) { return (Join-Path $env:TF_SDK_BIN $nom) }
        $f = Get-ChildItem "${env:ProgramFiles(x86)}\Windows Kits\10\bin\*\x64\$nom" -ErrorAction SilentlyContinue |
            Sort-Object { [version]$_.Directory.Parent.Name } -Descending | Select-Object -First 1
        if (-not $f) { throw "$nom introuvable : installez le SDK Windows." }
        $f.FullName
    }
    # Index des logos (tailles et échelles) : sans lui, Windows n'utilise que les noms exacts
    $makepri = & $outil 'makepri.exe'
    $config = Join-Path ([IO.Path]::GetTempPath()) ("priconfig-" + [guid]::NewGuid() + ".xml")
    & $makepri createconfig /cf $config /dq en-US_fr-FR_es-ES /o | Out-Host
    & $makepri new /pr $dossier /cf $config /mn (Join-Path $dossier 'AppxManifest.xml') /of (Join-Path $dossier 'resources.pri') /o | Out-Host
    Remove-Item $config -ErrorAction SilentlyContinue
    if ($LASTEXITCODE -ne 0) { throw "makepri a échoué ($LASTEXITCODE)" }

    $makeappx = & $outil 'makeappx.exe'
    & $makeappx pack /d $dossier /p $Sortie /o | Out-Host
    if ($LASTEXITCODE -ne 0) { throw "makeappx a échoué ($LASTEXITCODE)" }
    Write-Host "Paquet créé : $Sortie (version $version4, $($id.nom))"
} finally {
    Remove-Item $dossier -Recurse -Force
}

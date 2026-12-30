# Builds a release: installer and Stream Deck plugin. With -Publish both go to GitHub, with this
# version's section of CHANGELOG.md as the text the program shows before updating.
#   .\release.ps1            build and check only
#   .\release.ps1 -Publish   build, check and publish
param([switch]$Publish)
$ErrorActionPreference = 'Stop'
Set-Location $PSScriptRoot

function Invoke-Checked([scriptblock]$Command) {
    & $Command
    if ($LASTEXITCODE -ne 0) { throw "failed: $Command" }
}

$version = [regex]::Match((Get-Content Cargo.toml -Raw), '(?m)^version = "(.+?)"').Groups[1].Value
$notes = [regex]::Match((Get-Content CHANGELOG.md -Raw -Encoding utf8),
    "(?ms)^### Version $([regex]::Escape($version))\s*?\n(.*?)(?=^### |\z)").Groups[1].Value.Trim()
if (-not $notes) { throw "CHANGELOG.md has no section for version $version" }

# No user name or project path in the programs, and no extra runtime to install.
$separator = [char]0x1f
$env:CARGO_ENCODED_RUSTFLAGS = "--remap-path-prefix=$env:USERPROFILE=home$separator" +
    "--remap-path-prefix=$PSScriptRoot=.$separator-Ctarget-feature=+crt-static"
Invoke-Checked { cmd /c "start /low /b /wait cargo build --release --locked -j4" }
Push-Location streamdeck
Invoke-Checked { cmd /c "start /low /b /wait cargo build --release --locked -j4" }
Pop-Location

$folder = 'streamdeck\com.clipcinder.streamdeck.sdPlugin'
$plugin = 'App\com.clipcinder.streamdeck.streamDeckPlugin'
Copy-Item streamdeck\target\release\clipcinder-deck.exe $folder
New-Item -ItemType Directory -Force App | Out-Null
Remove-Item $plugin -ErrorAction SilentlyContinue
Invoke-Checked { python -I -m zipfile -c $plugin $folder }

foreach ($exe in 'target\release\clipcinder.exe', "$folder\clipcinder-deck.exe") {
    $bytes = [Text.Encoding]::GetEncoding(28591).GetString([IO.File]::ReadAllBytes((Resolve-Path $exe)))
    if ($bytes -match "Users.$([regex]::Escape($env:USERNAME))|vcruntime140") { throw "$exe is not clean" }
}

$iscc = if ($env:ISCC) { $env:ISCC } else { "$env:LOCALAPPDATA\Programs\Inno Setup 6\ISCC.exe" }
Invoke-Checked { & $iscc -Q installer\setup.iss }

# Both files belong to every release: the program updates from the first, people download the second by hand.
$files = 'installer\dist\ClipCinder-Setup.exe', $plugin
$files | ForEach-Object { Get-Item $_ | Select-Object Name, Length, LastWriteTime } | Format-Table -AutoSize
if (-not $Publish) { return 'Built. Nothing published.' }

$file = New-TemporaryFile
[IO.File]::WriteAllText($file, $notes)
Invoke-Checked { gh release create "v$version" $files --repo YippUndYapp/ClipCinder --title "ClipCinder $version" --notes-file $file --target (git rev-parse HEAD) }
Remove-Item $file

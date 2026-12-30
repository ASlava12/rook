param(
 [Parameter(Mandatory)][string]$Destination,
 [string]$Target, [string]$Terminal, [string]$Bin, [string]$Bridge, [string]$Runner, [string]$Wasm, [string]$Schema
)
if (!$Schema) { $Schema = "$PSScriptRoot\schema\target\release\rook-schema.exe" }
if (!$Wasm) { $Wasm = "$PSScriptRoot\wasm\target\release\rook-wasm.exe" }
$Mail = Join-Path (Split-Path -Parent $Wasm) 'rook-mail.exe'
$Reader = Join-Path (Split-Path -Parent $Wasm) 'rook-reader.exe'
$Office = Join-Path (Split-Path -Parent $Wasm) 'rook-office.exe'
if (!$Bridge) { $Bridge = "$PSScriptRoot\bridge\target\release\rook-bridge.exe" }
if (!$Target) { $Target = "$PSScriptRoot\..\target\release" }
if (!$Terminal) { $Terminal = "$PSScriptRoot\..\desktop\rterm\target\release\rook-rterm.exe" }
if (!$Bin) { $Bin = $Target }
if (!$Runner) { $Runner = "$PSScriptRoot\build\windows\x64\runner\Release" }
$ErrorActionPreference = 'Stop'
$root = (Resolve-Path "$PSScriptRoot\..").Path
if (Test-Path -LiteralPath $Destination) { throw 'Choose a new destination' }
foreach ($f in @("$runner\Rook.exe","$runner\pdfium.dll","$runner\data\flutter_assets\assets\outline.wasm","$runner\data\flutter_assets\assets\commits.wasm","$runner\data\flutter_assets\assets\lines.wasm","$runner\desktop_drop_plugin.dll","$runner\data\flutter_assets\NativeAssetsManifest.json","$Target\examples\rook_link.exe","$Bin\rookd.exe","$Bin\rook.exe",$Bridge,$Schema,$Wasm,$Office,$Reader,$Mail,$Terminal,"$root\desktop\whisper\ggml-base.bin","$root\desktop\whisper\whisper-cli.exe")) {
 if (!(Test-Path -LiteralPath $f -PathType Leaf)) { throw "Missing $f" }
}
# Flutter tests can leave a host-specific native_assets.json beside the runner.
# The release manifest is bundled under data/flutter_assets.
New-Item -ItemType Directory -Path $Destination | Out-Null
Get-ChildItem -LiteralPath $runner -Force | Where-Object Name -ne 'native_assets.json' | ForEach-Object {
 Copy-Item -LiteralPath $_.FullName -Destination $Destination -Recurse
}
$rt = "$Destination\runtime"
New-Item -ItemType Directory -Path "$rt\bin","$rt\share\rook","$rt\whisper" | Out-Null
Copy-Item -LiteralPath "$Bin\rook.exe","$Bin\rookd.exe","$Target\examples\rook_link.exe",$Bridge,$Schema,$Wasm,$Office,$Reader,$Mail,$Terminal -Destination "$rt\bin"
Copy-Item -Path "$root\desktop\whisper\*" -Destination "$rt\whisper" -Recurse
Copy-Item -LiteralPath "$root\skills" -Destination "$rt\share\rook" -Recurse
Copy-Item -LiteralPath "$root\LICENSE-APACHE","$root\LICENSE-MIT","$PSScriptRoot\README.md" -Destination $Destination

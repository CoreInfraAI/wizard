param([Parameter(Mandatory)][string]$Directory)
$ErrorActionPreference = 'Stop'
$fingerprint = 'DC0C62C4510CDCA54682786A068FC98808C4C310C4394C49E3F45C58A03B664F'
$product = (Get-Content "$PSScriptRoot/../tauri.conf.json" -Raw | ConvertFrom-Json).productName.Replace(' ', '-')
$signTool = Get-ChildItem "${env:ProgramFiles(x86)}/Windows Kits/10/bin/*/x64/signtool.exe" |
    Sort-Object FullName -Descending | Select-Object -First 1
if (!$signTool) { throw 'Windows SDK SignTool is required.' }

function Confirm-Signature([string]$Path) {
    & $signTool.FullName verify /pa /all /tw $Path
    if ($LASTEXITCODE -ne 0) { throw "SignTool verification failed for $Path" }
    $sig = Get-AuthenticodeSignature -LiteralPath $Path
    if ($sig.Status -ne 'Valid' -or !$sig.TimeStamperCertificate) {
        throw "Expected a valid timestamped Authenticode signature on $Path"
    }
    $hash = [Security.Cryptography.SHA256]::Create().ComputeHash($sig.SignerCertificate.RawData)
    if ([BitConverter]::ToString($hash).Replace('-', '') -ne $fingerprint) {
        throw "Unexpected publisher certificate on $Path"
    }
}

function Confirm-Machine([string]$Path, [System.Reflection.PortableExecutable.Machine]$Expected) {
    $pe = [System.Reflection.PortableExecutable.PEReader]::new([IO.File]::OpenRead($Path))
    try {
        $actual = $pe.PEHeaders.CoffHeader.Machine
        if ($actual -ne $Expected) { throw "Expected $Expected in $Path, found $actual" }
    } finally {
        $pe.Dispose()
    }
}

$files = @(Get-ChildItem -LiteralPath $Directory -Force)
if ($files.Count -ne 2) { throw "Expected exactly two installers in $Directory" }
$machines = [ordered]@{ x64 = 'Amd64'; arm64 = 'Arm64' }
foreach ($arch in $machines.Keys) {
    $installer = (Get-Item -LiteralPath "$Directory/$product-windows-$arch.exe").FullName
    Confirm-Signature $installer
    $payload = Join-Path ([IO.Path]::GetTempPath()) ([guid]::NewGuid().ToString())
    New-Item -ItemType Directory -Path $payload | Out-Null
    try {
        & 7z x -y "-o$payload" $installer wizard.exe | Out-Null
        if ($LASTEXITCODE -ne 0) { throw "Failed to extract $installer" }
        Confirm-Machine "$payload/wizard.exe" $machines[$arch]
        Confirm-Signature "$payload/wizard.exe"
    } finally {
        Remove-Item -LiteralPath $payload -Recurse -Force
    }
}

# Installs lumen-reach.exe so Lumen can minimize and close programs running as administrator
# without a prompt each time. Asks for administrator once.
#
# It signs the helper with a certificate made here, trusts that certificate on this PC, and then
# deletes the private key, so nothing else can ever be signed with it.
# Remove everything again with: scripts\install-reach.ps1 -Uninstall
param([switch]$Uninstall)

$ErrorActionPreference = 'Stop'
$subject = 'CN=Lumen Reach (this PC only)'
$folder = Join-Path $env:ProgramFiles 'Lumen'
$installed = Join-Path $folder 'lumen-reach.exe'
$built = Join-Path $PSScriptRoot '..\target\release\lumen-reach.exe'

if (-not $Uninstall -and -not (Test-Path $built)) {
    throw 'Build it first: cargo build --release -p lumen'
}

$me = New-Object Security.Principal.WindowsPrincipal([Security.Principal.WindowsIdentity]::GetCurrent())
if (-not $me.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)) {
    $arguments = @('-NoProfile', '-ExecutionPolicy', 'Bypass', '-File', "`"$PSCommandPath`"")
    if ($Uninstall) { $arguments += '-Uninstall' }
    $run = Start-Process powershell.exe -Verb RunAs -ArgumentList $arguments -Wait -PassThru
    if ($run.ExitCode -ne 0) { throw "It did not finish (exit code $($run.ExitCode))." }
    if ($Uninstall) { Write-Host 'Removed.' } else { Write-Host "Installed to $installed" }
    return
}

try {
    Get-ChildItem Cert:\LocalMachine\Root, Cert:\LocalMachine\My |
        Where-Object { $_.Subject -eq $subject } |
        Remove-Item

    if ($Uninstall) {
        if (Test-Path $installed) { Remove-Item $installed }
        if ((Test-Path $folder) -and -not (Get-ChildItem $folder)) { Remove-Item $folder }
        exit 0
    }

    New-Item -ItemType Directory -Force $folder | Out-Null
    Copy-Item $built $installed -Force

    $cert = New-SelfSignedCertificate -Type CodeSigningCert -Subject $subject `
        -CertStoreLocation Cert:\LocalMachine\My -KeyExportPolicy NonExportable `
        -NotAfter (Get-Date).AddYears(10)
    $public = Join-Path $folder 'lumen-reach.cer'
    try {
        Export-Certificate -Cert $cert -FilePath $public | Out-Null
        Import-Certificate -FilePath $public -CertStoreLocation Cert:\LocalMachine\Root | Out-Null
        $signed = Set-AuthenticodeSignature -FilePath $installed -Certificate $cert -HashAlgorithm SHA256
        if ($signed.Status -ne 'Valid') { throw "Signing failed: $($signed.StatusMessage)" }
    }
    finally {
        Remove-Item "Cert:\LocalMachine\My\$($cert.Thumbprint)" -DeleteKey
        Remove-Item $public -ErrorAction SilentlyContinue
    }
    exit 0
}
catch {
    Write-Host $_ -ForegroundColor Red
    Start-Sleep -Seconds 15
    exit 1
}

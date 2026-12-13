[CmdletBinding()]
param(
    [string]$ExePath,
    [switch]$SkipWinE,
    [switch]$Status,
    [string]$RegistryRootPath = 'Software\Classes',
    [string]$BackupPath = (Join-Path $env:LOCALAPPDATA 'LightCommander\default-explorer-backup.json')
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

$script:WinEClsid = '{52205fd8-5dfb-447d-801a-d0b52f2e83e1}'
$script:ManagedValueName = 'LightCommanderManaged'
$script:Hkcu = [Microsoft.Win32.Registry]::CurrentUser

function Join-RegPath {
    param([string]$Base, [string]$Child)
    $b = $Base.TrimEnd('\')
    if ([string]::IsNullOrEmpty($Child)) { return $b }
    return "$b\$($Child.TrimStart('\'))"
}

function Test-RegKeyExists {
    param([string]$SubKey)
    $k = $script:Hkcu.OpenSubKey($SubKey, $false)
    if ($null -ne $k) {
        $k.Dispose()
        return $true
    }
    return $false
}

function Read-RegValueBackup {
    param([string]$SubKey, [string]$ValueName)
    $k = $script:Hkcu.OpenSubKey($SubKey, $false)
    if ($null -eq $k) {
        return [ordered]@{ exists = $false; kind = $null; value = $null }
    }
    try {
        $val = $k.GetValue($ValueName, $null, [Microsoft.Win32.RegistryValueOptions]::DoNotExpandEnvironmentNames)
        if ($null -eq $val) {
            return [ordered]@{ exists = $false; kind = $null; value = $null }
        }
        $vk = $k.GetValueKind($ValueName)
        $kindStr = if ($vk -eq [Microsoft.Win32.RegistryValueKind]::ExpandString) { 'REG_EXPAND_SZ' } else { 'REG_SZ' }
        return [ordered]@{ exists = $true; kind = $kindStr; value = [string]$val }
    } finally {
        $k.Dispose()
    }
}

function Read-RegDword {
    param([string]$SubKey, [string]$ValueName)
    $k = $script:Hkcu.OpenSubKey($SubKey, $false)
    if ($null -eq $k) { return $null }
    try {
        $val = $k.GetValue($ValueName, $null)
        if ($null -eq $val) { return $null }
        return [int]$val
    } finally {
        $k.Dispose()
    }
}

function Set-RegString {
    param(
        [string]$SubKey,
        [string]$ValueName,
        [string]$Value,
        [Microsoft.Win32.RegistryValueKind]$Kind = [Microsoft.Win32.RegistryValueKind]::String
    )
    $k = $script:Hkcu.CreateSubKey($SubKey, $true)
    try {
        $k.SetValue($ValueName, $Value, $Kind)
    } finally {
        $k.Dispose()
    }
}

function Set-RegDword {
    param([string]$SubKey, [string]$ValueName, [int]$Value)
    $k = $script:Hkcu.CreateSubKey($SubKey, $true)
    try {
        $k.SetValue($ValueName, $Value, [Microsoft.Win32.RegistryValueKind]::DWord)
    } finally {
        $k.Dispose()
    }
}

function Remove-RegValueSafe {
    param([string]$SubKey, [string]$ValueName)
    $k = $script:Hkcu.OpenSubKey($SubKey, $true)
    if ($null -eq $k) { return }
    try {
        $k.DeleteValue($ValueName, $false)
    } finally {
        $k.Dispose()
    }
}

function Remove-RegKeyIfEmptyOrTree {
    param([string]$SubKey, [bool]$DeleteTree)
    if ($DeleteTree) {
        $script:Hkcu.DeleteSubKeyTree($SubKey, $false)
        return
    }
    $k = $script:Hkcu.OpenSubKey($SubKey, $false)
    if ($null -eq $k) { return }
    $isEmpty = ($k.SubKeyCount -eq 0 -and $k.ValueCount -eq 0)
    $k.Dispose()
    if ($isEmpty) {
        $script:Hkcu.DeleteSubKey($SubKey, $false)
    }
}

function Restore-RegValueBackup {
    param([string]$SubKey, [string]$ValueName, $Backup)
    if ($Backup.exists) {
        $kind = if ($Backup.kind -eq 'REG_EXPAND_SZ') {
            [Microsoft.Win32.RegistryValueKind]::ExpandString
        } else {
            [Microsoft.Win32.RegistryValueKind]::String
        }
        $val = if ($null -eq $Backup.value) { '' } else { [string]$Backup.value }
        Set-RegString -SubKey $SubKey -ValueName $ValueName -Value $val -Kind $kind
    } else {
        Remove-RegValueSafe -SubKey $SubKey -ValueName $ValueName
    }
}

function Test-LightCommanderCommand {
    param([string]$Cmd)
    if ([string]::IsNullOrWhiteSpace($Cmd)) { return $false }
    $lower = $Cmd.ToLowerInvariant()
    return $lower.Contains('lightcommander') -and $lower.Contains('--shell-open')
}

function Get-ExeFromCommand {
    param([string]$Raw)
    if ([string]::IsNullOrWhiteSpace($Raw)) { return $null }
    $t = $Raw.Trim()
    if ($t.StartsWith('"')) {
        $end = $t.IndexOf('"', 1)
        if ($end -gt 1) { return $t.Substring(1, $end - 1) }
        return $null
    }
    return ($t -split '\s+', 2)[0]
}

function Get-DefaultExplorerStatus {
    param([string]$RootPath, [string]$BkPath)
    $dirShell = Join-RegPath $RootPath 'Directory\shell'
    $dirOpen = Join-RegPath $dirShell 'open'
    $dirCmd = Join-RegPath $dirOpen 'command'
    $dirDef = Read-RegValueBackup $dirShell ''
    $dirCmdVal = Read-RegValueBackup $dirCmd ''
    $dirManaged = ((Read-RegDword $dirCmd $script:ManagedValueName) -eq 1) -or ((Read-RegDword $dirOpen $script:ManagedValueName) -eq 1) -or (Test-LightCommanderCommand $dirCmdVal.value)
    $dirReg = $dirManaged -and ($dirDef.value -ieq 'open')

    $drvShell = Join-RegPath $RootPath 'Drive\shell'
    $drvOpen = Join-RegPath $drvShell 'open'
    $drvCmd = Join-RegPath $drvOpen 'command'
    $drvDef = Read-RegValueBackup $drvShell ''
    $drvCmdVal = Read-RegValueBackup $drvCmd ''
    $drvManaged = ((Read-RegDword $drvCmd $script:ManagedValueName) -eq 1) -or ((Read-RegDword $drvOpen $script:ManagedValueName) -eq 1) -or (Test-LightCommanderCommand $drvCmdVal.value)
    $drvReg = $drvManaged -and ($drvDef.value -ieq 'open')

    $winENewCmd = Join-RegPath $RootPath "CLSID\$($script:WinEClsid)\shell\opennewwindow\command"
    $winEOpenCmd = Join-RegPath $RootPath "CLSID\$($script:WinEClsid)\shell\open\command"
    $winENewVal = Read-RegValueBackup $winENewCmd ''
    $winEOpenVal = Read-RegValueBackup $winEOpenCmd ''
    $winENewReg = ((Read-RegDword $winENewCmd $script:ManagedValueName) -eq 1) -or (Test-LightCommanderCommand $winENewVal.value)
    $winEOpenReg = ((Read-RegDword $winEOpenCmd $script:ManagedValueName) -eq 1) -or (Test-LightCommanderCommand $winEOpenVal.value)
    $winEReg = $winENewReg -and $winEOpenReg

    $regExe = $null
    if ($dirManaged -and $dirCmdVal.exists) { $regExe = Get-ExeFromCommand $dirCmdVal.value }
    elseif ($drvManaged -and $drvCmdVal.exists) { $regExe = Get-ExeFromCommand $drvCmdVal.value }
    elseif ($winENewReg -and $winENewVal.exists) { $regExe = Get-ExeFromCommand $winENewVal.value }

    return [pscustomobject]@{
        DirectoryRegistered = $dirReg
        DriveRegistered     = $drvReg
        WinERegistered      = $winEReg
        RegisteredExe       = $regExe
        BackupPresent       = (Test-Path -LiteralPath $BkPath -PathType Leaf)
    }
}

function Capture-VerbGroupBackup {
    param([string]$RootPath, [string]$ClassName)
    $shellKey = Join-RegPath $RootPath "$ClassName\shell"
    $openKey = Join-RegPath $shellKey 'open'
    $cmdKey = Join-RegPath $openKey 'command'
    return [ordered]@{
        shell_key_existed        = Test-RegKeyExists $shellKey
        shell_default            = Read-RegValueBackup $shellKey ''
        open_key_existed         = Test-RegKeyExists $openKey
        open_default             = Read-RegValueBackup $openKey ''
        command_key_existed      = Test-RegKeyExists $cmdKey
        command_default          = Read-RegValueBackup $cmdKey ''
        command_delegate_execute = Read-RegValueBackup $cmdKey 'DelegateExecute'
    }
}

function Capture-WinEBackup {
    param([string]$RootPath)
    $clsidKey = Join-RegPath $RootPath "CLSID\$($script:WinEClsid)"
    $shellKey = Join-RegPath $clsidKey 'shell'
    $openKey = Join-RegPath $shellKey 'open'
    $openCmdKey = Join-RegPath $openKey 'command'
    $newKey = Join-RegPath $shellKey 'opennewwindow'
    $newCmdKey = Join-RegPath $newKey 'command'
    return [ordered]@{
        clsid_key_existed                    = Test-RegKeyExists $clsidKey
        shell_key_existed                    = Test-RegKeyExists $shellKey
        open_key_existed                     = Test-RegKeyExists $openKey
        open_command_key_existed             = Test-RegKeyExists $openCmdKey
        open_command_default                 = Read-RegValueBackup $openCmdKey ''
        open_command_delegate_execute        = Read-RegValueBackup $openCmdKey 'DelegateExecute'
        opennewwindow_key_existed            = Test-RegKeyExists $newKey
        opennewwindow_command_key_existed    = Test-RegKeyExists $newCmdKey
        opennewwindow_command_default        = Read-RegValueBackup $newCmdKey ''
        opennewwindow_command_delegate_execute = Read-RegValueBackup $newCmdKey 'DelegateExecute'
    }
}

function Restore-WinEFromBackup {
    param([string]$RootPath, $Bk)
    $clsidKey = Join-RegPath $RootPath "CLSID\$($script:WinEClsid)"
    $shellKey = Join-RegPath $clsidKey 'shell'
    $openKey = Join-RegPath $shellKey 'open'
    $openCmdKey = Join-RegPath $openKey 'command'
    $newKey = Join-RegPath $shellKey 'opennewwindow'
    $newCmdKey = Join-RegPath $newKey 'command'

    if ($Bk.opennewwindow_command_key_existed) {
        Remove-RegValueSafe $newCmdKey $script:ManagedValueName
        Restore-RegValueBackup $newCmdKey '' $Bk.opennewwindow_command_default
        Restore-RegValueBackup $newCmdKey 'DelegateExecute' $Bk.opennewwindow_command_delegate_execute
    } else {
        Remove-RegKeyIfEmptyOrTree $newCmdKey $true
    }
    if (-not $Bk.opennewwindow_key_existed) { Remove-RegKeyIfEmptyOrTree $newKey $false }

    if ($Bk.open_command_key_existed) {
        Remove-RegValueSafe $openCmdKey $script:ManagedValueName
        Restore-RegValueBackup $openCmdKey '' $Bk.open_command_default
        Restore-RegValueBackup $openCmdKey 'DelegateExecute' $Bk.open_command_delegate_execute
    } else {
        Remove-RegKeyIfEmptyOrTree $openCmdKey $true
    }
    if (-not $Bk.open_key_existed) { Remove-RegKeyIfEmptyOrTree $openKey $false }
    if (-not $Bk.shell_key_existed) { Remove-RegKeyIfEmptyOrTree $shellKey $false }
    if (-not $Bk.clsid_key_existed) {
        Remove-RegKeyIfEmptyOrTree $clsidKey $false
        Remove-RegKeyIfEmptyOrTree (Join-RegPath $RootPath 'CLSID') $false
    }
}

function Clean-WinEUnbacked {
    param([string]$RootPath)
    $clsidKey = Join-RegPath $RootPath "CLSID\$($script:WinEClsid)"
    $shellKey = Join-RegPath $clsidKey 'shell'
    foreach ($verb in @('opennewwindow', 'open')) {
        $verbKey = Join-RegPath $shellKey $verb
        $cmdKey = Join-RegPath $verbKey 'command'
        $cmdVal = Read-RegValueBackup $cmdKey ''
        $managed = (Read-RegDword $cmdKey $script:ManagedValueName) -eq 1
        if ($managed -or (Test-LightCommanderCommand $cmdVal.value)) {
            Remove-RegKeyIfEmptyOrTree $cmdKey $true
            Remove-RegKeyIfEmptyOrTree $verbKey $false
        }
    }
    Remove-RegKeyIfEmptyOrTree $shellKey $false
    Remove-RegKeyIfEmptyOrTree $clsidKey $false
    Remove-RegKeyIfEmptyOrTree (Join-RegPath $RootPath 'CLSID') $false
}

function Invoke-ShellAssocNotify {
    param([string]$RootPath)
    if ($RootPath.Trim('\') -ieq 'Software\Classes') {
        if (-not ('LightCommanderShell.NativeMethods' -as [type])) {
            Add-Type -Namespace LightCommanderShell -Name NativeMethods -MemberDefinition @'
                [System.Runtime.InteropServices.DllImport("shell32.dll")]
                public static extern void SHChangeNotify(int wEventId, uint uFlags, System.IntPtr dwItem1, System.IntPtr dwItem2);
'@
        }
        [LightCommanderShell.NativeMethods]::SHChangeNotify(0x08000000, 0, [System.IntPtr]::Zero, [System.IntPtr]::Zero)
    }
}

function Resolve-LightCommanderExe {
    param([string]$Requested)
    if (-not [string]::IsNullOrWhiteSpace($Requested)) {
        $resolved = (Resolve-Path -LiteralPath $Requested -ErrorAction Stop).Path
        if (-not (Test-Path -LiteralPath $resolved -PathType Leaf)) {
            throw "Executable not found: $resolved"
        }
        return $resolved
    }
    $repoRoot = Split-Path -Parent $PSScriptRoot
    $candidates = @(
        (Join-Path $repoRoot 'target\release\lightcommander.exe'),
        (Join-Path $PSScriptRoot 'lightcommander.exe'),
        (Join-Path $repoRoot 'lightcommander.exe'),
        (Join-Path $repoRoot 'target\debug\lightcommander.exe')
    )
    foreach ($c in $candidates) {
        if (Test-Path -LiteralPath $c -PathType Leaf) {
            return (Resolve-Path -LiteralPath $c).Path
        }
    }
    throw "Could not locate lightcommander.exe. Pass -ExePath <path-to-lightcommander.exe>."
}

if ($Status) {
    $st = Get-DefaultExplorerStatus -RootPath $RegistryRootPath -BkPath $BackupPath
    Write-Output $st
    exit 0
}

$resolvedExe = Resolve-LightCommanderExe -Requested $ExePath

if (-not (Test-Path -LiteralPath $BackupPath -PathType Leaf)) {
    $backupDir = Split-Path -Parent $BackupPath
    if (-not [string]::IsNullOrEmpty($backupDir)) {
        New-Item -ItemType Directory -Path $backupDir -Force | Out-Null
    }
    $snapshot = [ordered]@{
        version        = 1
        registered_exe = $resolvedExe
        directory      = Capture-VerbGroupBackup -RootPath $RegistryRootPath -ClassName 'Directory'
        drive          = Capture-VerbGroupBackup -RootPath $RegistryRootPath -ClassName 'Drive'
        win_e          = Capture-WinEBackup -RootPath $RegistryRootPath
    }
    $json = $snapshot | ConvertTo-Json -Depth 6
    $utf8NoBom = New-Object System.Text.UTF8Encoding($false)
    [System.IO.File]::WriteAllText($BackupPath, $json, $utf8NoBom)
}

$folderCmd = "`"$resolvedExe`" --shell-open `"%1`""
$homeCmd = "`"$resolvedExe`" --shell-open"

foreach ($cls in @('Directory', 'Drive')) {
    $shellKey = Join-RegPath $RegistryRootPath "$cls\shell"
    $openKey = Join-RegPath $shellKey 'open'
    $cmdKey = Join-RegPath $openKey 'command'
    Set-RegString -SubKey $shellKey -ValueName '' -Value 'open'
    Set-RegString -SubKey $openKey -ValueName '' -Value 'Open'
    Set-RegDword -SubKey $openKey -ValueName $script:ManagedValueName -Value 1
    Set-RegString -SubKey $cmdKey -ValueName '' -Value $folderCmd
    Set-RegString -SubKey $cmdKey -ValueName 'DelegateExecute' -Value ''
    Set-RegDword -SubKey $cmdKey -ValueName $script:ManagedValueName -Value 1
}

if (-not $SkipWinE) {
    foreach ($verb in @('opennewwindow', 'open')) {
        $cmdKey = Join-RegPath $RegistryRootPath "CLSID\$($script:WinEClsid)\shell\$verb\command"
        Set-RegString -SubKey $cmdKey -ValueName '' -Value $homeCmd
        Set-RegString -SubKey $cmdKey -ValueName 'DelegateExecute' -Value ''
        Set-RegDword -SubKey $cmdKey -ValueName $script:ManagedValueName -Value 1
    }
} else {
    $restoredWinE = $false
    if (Test-Path -LiteralPath $BackupPath -PathType Leaf) {
        try {
            $parsed = Get-Content -LiteralPath $BackupPath -Raw -Encoding UTF8 | ConvertFrom-Json
            if ($null -ne $parsed.win_e) {
                Restore-WinEFromBackup -RootPath $RegistryRootPath -Bk $parsed.win_e
                $restoredWinE = $true
            }
        } catch {
            $restoredWinE = $false
        }
    }
    if (-not $restoredWinE) {
        Clean-WinEUnbacked -RootPath $RegistryRootPath
    }
}

Invoke-ShellAssocNotify -RootPath $RegistryRootPath

$final = Get-DefaultExplorerStatus -RootPath $RegistryRootPath -BkPath $BackupPath
Write-Host "LightCommander set as default file explorer (HKCU\$RegistryRootPath)."
Write-Host "  Executable : $($final.RegisteredExe)"
Write-Host "  Folders    : $($final.DirectoryRegistered)"
Write-Host "  Drives     : $($final.DriveRegistered)"
Write-Host "  Win+E      : $($final.WinERegistered)"
Write-Host "  Backup     : $BackupPath"
Write-Host "To roll back later, run: .\scripts\restore-default-explorer.ps1"

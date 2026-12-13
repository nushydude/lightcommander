[CmdletBinding()]
param(
    [switch]$Force,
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

function Restore-VerbGroupFromBackup {
    param([string]$RootPath, [string]$ClassName, $Bk)
    $classKey = Join-RegPath $RootPath $ClassName
    $shellKey = Join-RegPath $classKey 'shell'
    $openKey = Join-RegPath $shellKey 'open'
    $cmdKey = Join-RegPath $openKey 'command'

    if ($Bk.command_key_existed) {
        Remove-RegValueSafe $cmdKey $script:ManagedValueName
        Restore-RegValueBackup $cmdKey '' $Bk.command_default
        Restore-RegValueBackup $cmdKey 'DelegateExecute' $Bk.command_delegate_execute
    } else {
        Remove-RegKeyIfEmptyOrTree $cmdKey $true
    }

    if ($Bk.open_key_existed) {
        Remove-RegValueSafe $openKey $script:ManagedValueName
        Restore-RegValueBackup $openKey '' $Bk.open_default
    } else {
        Remove-RegValueSafe $openKey $script:ManagedValueName
        Remove-RegValueSafe $openKey ''
        Remove-RegKeyIfEmptyOrTree $openKey $false
    }

    if ($Bk.shell_key_existed) {
        Restore-RegValueBackup $shellKey '' $Bk.shell_default
    } else {
        Remove-RegValueSafe $shellKey ''
        Remove-RegKeyIfEmptyOrTree $shellKey $false
        Remove-RegKeyIfEmptyOrTree $classKey $false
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

function Clean-VerbGroupUnbacked {
    param([string]$RootPath, [string]$ClassName, [bool]$IsForce)
    $classKey = Join-RegPath $RootPath $ClassName
    $shellKey = Join-RegPath $classKey 'shell'
    $openKey = Join-RegPath $shellKey 'open'
    $cmdKey = Join-RegPath $openKey 'command'

    $cmdVal = Read-RegValueBackup $cmdKey ''
    $cmdManaged = (Read-RegDword $cmdKey $script:ManagedValueName) -eq 1
    $openManaged = (Read-RegDword $openKey $script:ManagedValueName) -eq 1
    $cmdIsLc = Test-LightCommanderCommand $cmdVal.value

    if ($IsForce -or $cmdManaged -or $cmdIsLc) {
        Remove-RegKeyIfEmptyOrTree $cmdKey $true
    }
    if ($IsForce -or $openManaged -or $cmdIsLc) {
        Remove-RegValueSafe $openKey $script:ManagedValueName
        $openDef = Read-RegValueBackup $openKey ''
        if ($IsForce -or ($openDef.value -ieq 'open')) {
            Remove-RegValueSafe $openKey ''
        }
        Remove-RegKeyIfEmptyOrTree $openKey $false
    }

    $shellDef = Read-RegValueBackup $shellKey ''
    if ($IsForce -or ($shellDef.value -ieq 'open')) {
        Remove-RegValueSafe $shellKey ''
    }
    Remove-RegKeyIfEmptyOrTree $shellKey $false
    Remove-RegKeyIfEmptyOrTree $classKey $false
}

function Clean-WinEUnbacked {
    param([string]$RootPath, [bool]$IsForce)
    $clsidKey = Join-RegPath $RootPath "CLSID\$($script:WinEClsid)"
    $shellKey = Join-RegPath $clsidKey 'shell'
    foreach ($verb in @('opennewwindow', 'open')) {
        $verbKey = Join-RegPath $shellKey $verb
        $cmdKey = Join-RegPath $verbKey 'command'
        $cmdVal = Read-RegValueBackup $cmdKey ''
        $managed = (Read-RegDword $cmdKey $script:ManagedValueName) -eq 1
        if ($IsForce -or $managed -or (Test-LightCommanderCommand $cmdVal.value)) {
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

if ($Status) {
    $st = Get-DefaultExplorerStatus -RootPath $RegistryRootPath -BkPath $BackupPath
    Write-Output $st
    exit 0
}

$parsedBackup = $null
if (Test-Path -LiteralPath $BackupPath -PathType Leaf) {
    try {
        $parsedBackup = Get-Content -LiteralPath $BackupPath -Raw -Encoding UTF8 | ConvertFrom-Json
    } catch {
        $corruptPath = [System.IO.Path]::ChangeExtension($BackupPath, '.json.corrupt')
        if (-not (Test-Path -LiteralPath $corruptPath)) {
            Copy-Item -LiteralPath $BackupPath -Destination $corruptPath -Force
        }
        $parsedBackup = $null
    }
}

if ($null -ne $parsedBackup -and $null -ne $parsedBackup.directory -and $null -ne $parsedBackup.drive -and $null -ne $parsedBackup.win_e) {
    Restore-VerbGroupFromBackup -RootPath $RegistryRootPath -ClassName 'Directory' -Bk $parsedBackup.directory
    Restore-VerbGroupFromBackup -RootPath $RegistryRootPath -ClassName 'Drive' -Bk $parsedBackup.drive
    Restore-WinEFromBackup -RootPath $RegistryRootPath -Bk $parsedBackup.win_e
    Remove-Item -LiteralPath $BackupPath -Force
    Write-Host "Restored Windows File Explorer from backup snapshot ($BackupPath)."
} else {
    Clean-VerbGroupUnbacked -RootPath $RegistryRootPath -ClassName 'Directory' -IsForce ([bool]$Force)
    Clean-VerbGroupUnbacked -RootPath $RegistryRootPath -ClassName 'Drive' -IsForce ([bool]$Force)
    Clean-WinEUnbacked -RootPath $RegistryRootPath -IsForce ([bool]$Force)
    Write-Host "Cleaned LightCommander File Explorer overrides under HKCU\$RegistryRootPath."
}

Invoke-ShellAssocNotify -RootPath $RegistryRootPath

$final = Get-DefaultExplorerStatus -RootPath $RegistryRootPath -BkPath $BackupPath
Write-Host "  Folders registered : $($final.DirectoryRegistered)"
Write-Host "  Drives registered  : $($final.DriveRegistered)"
Write-Host "  Win+E registered   : $($final.WinERegistered)"

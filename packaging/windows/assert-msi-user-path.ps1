function Test-MsiPathContainsDirectory([string] $PathValue, [string] $Directory) {
    $normalizedDirectory = $Directory.Replace('/', '\').TrimEnd('\')
    $normalizedEntries = $PathValue -split ';' | ForEach-Object {
        $_.Replace('/', '\').TrimEnd('\')
    }
    return $normalizedEntries -contains $normalizedDirectory
}

function Assert-MsiUserPath {
    param(
        [Parameter(Mandatory)] [string] $Installed,
        [switch] $Uninstalled
    )

    $directory = Split-Path -LiteralPath $Installed
    $userPath = [Environment]::GetEnvironmentVariable('Path', 'User')
    $containsDirectory = Test-MsiPathContainsDirectory $userPath $directory
    if ($Uninstalled) {
        if ($containsDirectory) {
            throw "PATH smoke: user PATH retained '$directory' after MSI uninstall"
        }
        return
    }

    if (-not $containsDirectory) {
        $entries = $userPath -split ';' | Where-Object { $_ }
        $relatedEntries = @($entries | Where-Object { $_ -like '*mini-agent*' })
        throw "PATH smoke: user PATH lacks '$directory' after MSI install. Entries: $(@($entries).Count). Related entries: [$($relatedEntries -join '; ')]"
    }

    # A new shell reads the machine and user PATH values in that order.
    $resolved = & pwsh -NoProfile -Command @'
$machinePath = [Environment]::GetEnvironmentVariable('Path', 'Machine')
$userPath = [Environment]::GetEnvironmentVariable('Path', 'User')
$env:Path = "$machinePath;$userPath"
(Get-Command mini-agent.exe -CommandType Application -ErrorAction Stop).Source
'@
    if ($LASTEXITCODE -ne 0 -or $resolved -ne $Installed) {
        throw "PATH smoke: bare-name resolution returned '$resolved', expected '$Installed'"
    }
}

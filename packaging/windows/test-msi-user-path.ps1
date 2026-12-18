$ErrorActionPreference = 'Stop'
. "$PSScriptRoot/assert-msi-user-path.ps1"

$directory = 'C:\Users\runneradmin\AppData\Local\Programs\mini-agent'
if (-not (Test-MsiPathContainsDirectory "C:\Tools;$directory\;D:\Other" $directory)) {
    throw 'MSI directory properties can end in a separator'
}
if (-not (Test-MsiPathContainsDirectory ($directory.ToUpper().Replace('\', '/')) "$directory\")) {
    throw 'Equivalent paths can differ in case or separator style'
}
foreach ($unrelated in @('', 'mini-agent\', "${directory}-old", "$directory\bin")) {
    if (Test-MsiPathContainsDirectory $unrelated $directory) {
        throw "Unexpected PATH membership for '$unrelated'"
    }
}

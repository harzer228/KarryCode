# PowerShell can deny Remove-Item on a writable AppContainer
# file. FileInfo still runs under the same token and inside the same job.
$kcRemoveItem = Get-Command Remove-Item -CommandType Cmdlet -ErrorAction Stop
function Remove-Item {
    if ($args.Count -notin 2,3 -or $args[-1] -ne '-Force' -or
        ($args.Count -eq 3 -and $args[0] -notin '-Path','-LiteralPath') -or
        $args[-2] -isnot [string] -or $args[-2] -match '[*?\[\]]' -or
        $WhatIfPreference -or $MyInvocation.ExpectingInput) {
        & $kcRemoveItem @args
        return
    }
    $item = Get-Item -LiteralPath $args[-2] -Force -ErrorAction Stop
    if ($item.PSIsContainer -or $item.PSProvider.Name -ne 'FileSystem' -or
        ($item.Attributes -band [IO.FileAttributes]::ReparsePoint) -or
        -not $item.FullName.StartsWith($kcBase + '\')) {
        & $kcRemoveItem @args
        return
    }
    try {
        & $kcRemoveItem -LiteralPath $args[-2] -Force -ErrorAction Stop
    } catch [UnauthorizedAccessException] {
        if ($ExecutionContext.SessionState.LanguageMode -ne 'FullLanguage') {
            throw 'Sandbox delete unavailable. Use apply_changes with kind delete.'
        }
        $item.Delete()
    }
}

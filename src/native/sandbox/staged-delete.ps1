# PowerShell can deny Remove-Item on a writable AppContainer file or directory.
# Direct .NET FileInfo/DirectoryInfo deletion still runs under the same AppContainer token
# and inside the same job, strictly confined to `$kcBase` without following reparse points.
$kcRemoveItem = Get-Command Remove-Item -CommandType Cmdlet -ErrorAction Stop
function Remove-Item {
    [CmdletBinding(SupportsShouldProcess = $true)]
    param(
        [Parameter(Position = 0, ValueFromPipeline = $true, ValueFromPipelineByPropertyName = $true)]
        [Alias('PSPath')]
        [string[]] $Path,
        [string[]] $LiteralPath,
        [switch] $Force,
        [switch] $Recurse,
        [Parameter(ValueFromRemainingArguments = $true)]
        [object[]] $Remaining
    )
    process {
        $targets = @()
        $isLiteral = $false
        if ($LiteralPath) {
            $targets = $LiteralPath
            $isLiteral = $true
        } elseif ($Path) {
            $targets = $Path
        }
        $hasConfirm = $PSBoundParameters.ContainsKey('Confirm')
        if ($WhatIfPreference -or $hasConfirm -or $Remaining.Count -gt 0 -or $targets.Count -eq 0) {
            $forward = @{}
            if ($LiteralPath) { $forward['LiteralPath'] = $LiteralPath }
            elseif ($Path) { $forward['Path'] = $Path }
            if ($Force) { $forward['Force'] = $true }
            if ($Recurse) { $forward['Recurse'] = $true }
            if ($hasConfirm) { $forward['Confirm'] = $PSBoundParameters['Confirm'] }
            & $kcRemoveItem @forward @Remaining
            return
        }
        foreach ($target in $targets) {
            if (-not $isLiteral -and $target -match '[*?\[\]]') {
                $forward = @{ Path = $target }
                if ($Force) { $forward['Force'] = $true }
                if ($Recurse) { $forward['Recurse'] = $true }
                & $kcRemoveItem @forward
                continue
            }
            $item = Get-Item -LiteralPath $target -Force -ErrorAction Stop
            if ($item.PSProvider.Name -ne 'FileSystem' -or
                ($item.Attributes -band [IO.FileAttributes]::ReparsePoint) -or
                -not $item.FullName.StartsWith($kcBase + '\', [StringComparison]::OrdinalIgnoreCase)) {
                $forward = @{ LiteralPath = $target }
                if ($Force) { $forward['Force'] = $true }
                if ($Recurse) { $forward['Recurse'] = $true }
                & $kcRemoveItem @forward
                continue
            }
            try {
                $forward = @{ LiteralPath = $target; ErrorAction = 'Stop' }
                if ($Force) { $forward['Force'] = $true }
                if ($Recurse) { $forward['Recurse'] = $true }
                & $kcRemoveItem @forward
            } catch [UnauthorizedAccessException] {
                if ($ExecutionContext.SessionState.LanguageMode -ne 'FullLanguage') {
                    throw 'Sandbox delete unavailable. Use apply_changes with kind delete.'
                }
                if ($item.PSIsContainer) {
                    if (-not $Recurse -and (Get-ChildItem -LiteralPath $item.FullName -Force | Select-Object -First 1)) {
                        throw
                    }
                    $item.Delete($true)
                } else {
                    $item.Delete()
                }
            }
        }
    }
}

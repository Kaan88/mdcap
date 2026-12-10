function ConvertFrom-BatchPoll([string]$Reply) {
    $Reply = $Reply.Trim()
    if ($Reply -match '^DONE\s+(\d+)$') {
        return [pscustomobject]@{ State = 'Done'; ExitCode = [int]$Matches[1] }
    }
    if ($Reply -eq 'STARTING') {
        return [pscustomobject]@{ State = 'Starting' }
    }
    if ($Reply -eq 'RUNNING') { return [pscustomobject]@{ State = 'Running' } }
    if ($Reply -eq 'EXITED') { return [pscustomobject]@{ State = 'Exited' } }
    if ($Reply -match '^STARTED\s+(\d+)\s') {
        $taskPid = [regex]::Escape($Matches[1])
        if ($Reply -match ('(?im)^"powershell\.exe","' + $taskPid + '",')) {
            return [pscustomobject]@{ State = 'Running' }
        }
        if ($Reply -match '(?im)^INFO: No tasks are running which match the specified criteria\.\s*$' -or
            $Reply -match ('(?m)^"[^"]+","' + $taskPid + '",')) {
            return [pscustomobject]@{ State = 'Exited' }
        }
    }
    return [pscustomobject]@{ State = 'Unknown' }
}

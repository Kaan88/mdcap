function Test-BatchStageSelected([string]$Phase, [string]$Item, [string[]]$Patterns) {
    if (!$Patterns) { return $true }
    foreach ($pattern in $Patterns) {
        if ($Item -like $pattern -or "$Phase/$Item" -like $pattern) { return $true }
    }
    return $false
}

function Get-BatchTestStageName($Test, [int]$Repeat) {
    $Test.Crate + '-' + ($Test.Test -replace '::', '-') + "-$Repeat"
}

function Test-BatchLongTakeRequested([string[]]$Patterns) {
    return 'long-take' -in $Patterns -or 'r26/long-take' -in $Patterns
}

function Get-BatchStagePlan([string[]]$Phases, [object[]]$Inventory, [string[]]$Patterns) {
    foreach ($name in $Phases) {
        $items = @(switch ($name) {
            regression { 'ordinary-workspace' }
            r26 {
                'native-10min'
                if (Test-BatchLongTakeRequested $Patterns) { 'long-take' }
                'first-flush', 'second-flush', 'steady', 'paused',
                'recovered-editor', 'hdr-display', 'disk-start-refused', 'low-disk', 'short-scratch', 'enospc',
                'idle-10min', 'media-probe', 'manual-playback'
                $Inventory | Where-Object Scope -eq 'main-window-hand' | ForEach-Object { $_.Test }
            }
            'gpu-held' {
                'hardware-gate', 'desktop-A', 'desktop-B', 'bitblt-determinism',
                'desktop-D', 'display-off-D', 'acquire-only-A', 'acquire-only-B'
            }
            r19c { 'bar-and-pill', 'deferred-editor' }
            'product-record' {
                $Inventory | Where-Object Scope -eq 'product-record' | ForEach-Object { $_.Test }
                'product-route'
            }
        })
        foreach ($test in $Inventory) {
            if ($test.Scope -eq 'product-record') { continue }
            if ($name -eq 'regression' -and $test.Scope -eq 'gpu-held') {
                $items += $test.Test
                continue
            }
            $included = switch ($name) {
                regression { $test.Scope -ne 'main-window-hand' }
                r26 { $test.Scope -eq 'hdr' -or $test.Test -eq 'window::live_window_accept_resize_and_close_keeps_the_clip' }
                'gpu-held' { $test.Scope -eq 'gpu-held' }
                r19c { $test.Test -match 'live_controls_are_excluded_and_do_not_activate|minimized_window_hides_and_restores_recording_bar' }
            }
            if ($included) {
                foreach ($repeat in 1..([int]$test.Repeat)) { $items += Get-BatchTestStageName $test $repeat }
            }
        }
        foreach ($item in $items) {
            if (Test-BatchStageSelected $name $item $Patterns) {
                [pscustomobject]@{ Phase = $name; Item = $item }
            }
        }
    }
}

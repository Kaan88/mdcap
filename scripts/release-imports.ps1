function Assert-MdcapReleaseImports([string]$Name, [string[]]$Dlls) {
    if (!$Dlls.Count) { throw "No PE imports were parsed for $Name." }
    $crt = @($Dlls -match '^(?:VCRUNTIME140.*|api-ms-win-crt-.*|ucrtbase|MSVCP140.*)\.dll$')
    if ($crt.Count) { throw "$Name imports dynamic CRT DLLs ($($crt -join ', '))." }

    # Allow only the Windows DLLs already imported directly or through delay load.
    $allowed = @(
        'advapi32.dll', 'api-ms-win-core-synch-l1-2-0.dll', 'kernel32.dll', 'ntdll.dll',
        'oleaut32.dll', 'shell32.dll', 'user32.dll', 'wtsapi32.dll'
    )
    if ($Name -ieq 'mdcap-app.exe') {
        $allowed += @(
            'api-ms-win-core-winrt-error-l1-1-0.dll', 'api-ms-win-core-winrt-l1-1-0.dll',
            'api-ms-win-shcore-scaling-l1-1-1.dll', 'bcrypt.dll', 'bcryptprimitives.dll', 'combase.dll',
            'comctl32.dll', 'comdlg32.dll', 'mmdevapi.dll',
            'd3d11.dll', 'd3dcompiler_47.dll', 'dwmapi.dll', 'dwrite.dll', 'dxgi.dll',
            'gdi32.dll', 'imm32.dll', 'mfplat.dll', 'ole32.dll', 'powrprof.dll',
            'propsys.dll', 'psapi.dll', 'uiautomationcore.dll', 'uxtheme.dll', 'winhttp.dll'
        )
    }
    $unexpected = @($Dlls | Where-Object { $_ -notin $allowed })
    if ($unexpected.Count) { throw "$Name imports unexpected DLLs ($($unexpected -join ', '))." }
}

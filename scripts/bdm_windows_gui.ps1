# Run only after bdm_windows_package.py verify in a fresh Windows Actions job.
$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest

function Get-RendererEvidence([string[]]$Lines, [int]$ProcessId, [string]$Commit) {
    # diagnostics::event writes one line per event. Only credit the launched process.
    $events = @($Lines | Where-Object { $_ -match "^unix_ms=\d+ pid=$ProcessId " } |
        ForEach-Object { $_ -replace '^unix_ms=\d+ pid=\d+ ', '' })
    if ($Commit -cnotmatch '^[0-9a-f]{40}$' -or
        -not ($events -cmatch "^startup version=\S+ revision=$Commit os=windows arch=x86_64 debug=false ") -or
        -not ($events -ceq 'shutdown result=ok') -or
        ($events -match '^native window failed|^shutdown result=error')) {
        throw 'Missing matching release startup or clean desktop shutdown.'
    }
    $ready = @($events -cmatch '^renderer=(dx12|glow) phase=ready$')
    if ($ready.Count -ne 1) { throw 'Expected exactly one ready renderer.' }
    $fallback = [bool]($events -cmatch '^renderer=dx12 fallback=glow ')
    if ($ready[0] -eq 'renderer=glow phase=ready') {
        if (-not $fallback) { throw 'Unexpected Glow startup without a recorded auto fallback.' }
        return @{ renderer = 'glow'; fallback = $true; adapter_type = 'unknown' }
    }
    $adapter = @($events -cmatch '^adapter=')
    if ($fallback -or $adapter.Count -ne 1 -or
        $adapter[0] -cnotmatch '^adapter=".*" type=(\w+) backend=Dx12 driver=') {
        throw 'The active DX12 adapter was not identified.'
    }
    return @{ renderer = 'dx12'; fallback = $false; adapter_type = $Matches[1] }
}

function Test-NativeCapture {
    $capture = Join-Path $env:RUNNER_TEMP 'bdm-windows-gui'
    New-Item -ItemType Directory -Path $capture | Out-Null
    $desktop = Join-Path $env:RUNNER_TEMP 'bdm-windows-downloaded/bdm-desktop.exe'
    $arguments = '--renderer auto --capture "{0}" --capture-agent-board' -f $capture
    $app = Start-Process -FilePath $desktop -ArgumentList $arguments -PassThru
    if (-not $app.WaitForExit(60000)) {
        Stop-Process -Id $app.Id -Force -ErrorAction SilentlyContinue
        throw 'Packaged desktop did not finish native capture in 60 seconds.'
    }
    if ($app.ExitCode -ne 0 -or (Get-Item -LiteralPath (Join-Path $capture 'capture.complete')).Length -eq 0) {
        throw "Windows GUI capture failed or did not complete; exit code $($app.ExitCode)."
    }
    $lines = Get-Content -LiteralPath (Join-Path $capture 'logs/desktop.log')
    $backend = Get-RendererEvidence $lines $app.Id $env:GITHUB_SHA
    Add-Type -AssemblyName System.Drawing
    $images = foreach ($name in @('agent-board.png', 'agent-review.png')) {
        $path = Join-Path $capture $name
        $image = [System.Drawing.Bitmap]::new($path)
        try {
            $colors = [System.Collections.Generic.HashSet[int]]::new()
            for ($y = 0; $y -lt $image.Height; $y += 8) {
                for ($x = 0; $x -lt $image.Width; $x += 8) {
                    [void]$colors.Add($image.GetPixel($x, $y).ToArgb())
                }
            }
            if ($colors.Count -lt 8) { throw "Blank or invalid Windows capture: $name" }
            @{ name = $name; width = $image.Width; height = $image.Height
               sha256 = (Get-FileHash -LiteralPath $path -Algorithm SHA256).Hash }
        } finally {
            $image.Dispose()
        }
    }
    if ($images[0].sha256 -eq $images[1].sha256) { throw 'Board and review captures are identical.' }
    $report = @{
        status = 'SYNTHETIC_PASS'; package_id = $env:BDM_PACKAGE_ID
        commit = $env:GITHUB_SHA; head = $env:BDM_HEAD_SHA; run_id = $env:GITHUB_RUN_ID
        attempt = $env:GITHUB_RUN_ATTEMPT; desktop_sha256 = (Get-FileHash -LiteralPath $desktop -Algorithm SHA256).Hash
        os = [System.Environment]::OSVersion.VersionString; backend = $backend; images = $images
    }
    $json = $report | ConvertTo-Json -Depth 4
    $json | Set-Content -LiteralPath (Join-Path $capture 'gui.json') -Encoding utf8
    $json | Write-Output
    "### Windows GUI · SYNTHETIC_PASS" >> $env:GITHUB_STEP_SUMMARY
    "便携包在 Windows runner 上完成工作台和审核截图。Cpu 是软件适配器，Glow 回退不代表 DX12 成功；未验证实体 GPU、中文输入、DPI 或 RDP 重连。" >> $env:GITHUB_STEP_SUMMARY
    '~~~json', $json, '~~~' | Out-File -FilePath $env:GITHUB_STEP_SUMMARY -Append -Encoding utf8
}

# Dot-sourcing exposes the log verifier to offline tests without starting the GUI.
if ($MyInvocation.InvocationName -ne '.') { Test-NativeCapture }

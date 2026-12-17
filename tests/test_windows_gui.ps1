# Synthetic renderer logs only. No window, command-line executable or model involved.
. (Join-Path $PSScriptRoot '../scripts/bdm_windows_gui.ps1')
$commit = 'a' * 40
$start = "unix_ms=1 pid=7 startup version=1.0 revision=$commit os=windows arch=x86_64 debug=false executable=`"bdm-desktop.exe`""
$adapter = 'unix_ms=2 pid=7 adapter="Microsoft Basic Render Driver" type=Cpu backend=Dx12 driver="test"'
$dx = 'unix_ms=3 pid=7 renderer=dx12 phase=ready'
$glow = 'unix_ms=3 pid=7 renderer=glow phase=ready'
$fallback = 'unix_ms=2 pid=7 renderer=dx12 fallback=glow error=test'
$stop = 'unix_ms=4 pid=7 shutdown result=ok'
$dxLines = @($start, $adapter, $dx, $stop)
$cpu = Get-RendererEvidence $dxLines 7 $commit
if ($cpu.renderer -ne 'dx12' -or $cpu.adapter_type -ne 'Cpu' -or $cpu.fallback) {
    throw 'DX12 software adapter was misclassified.'
}
$gl = Get-RendererEvidence @($start, $fallback, $glow, $stop) 7 $commit
if ($gl.renderer -ne 'glow' -or -not $gl.fallback -or $gl.adapter_type -ne 'unknown') {
    throw 'Auto fallback was misclassified.'
}

function Assert-Blocked([string[]]$Lines) {
    try { Get-RendererEvidence $Lines 7 $commit | Out-Null }
    catch { return }
    throw 'Invalid renderer evidence was accepted.'
}
Assert-Blocked @($start, $adapter, $dx)
Assert-Blocked @($start, $dx, $stop)
Assert-Blocked @($start, $glow, $stop)
Assert-Blocked @($start, $adapter, $dx, $glow, $stop)
Assert-Blocked @($start, ($adapter.Replace('Dx12', 'Vulkan')), $dx, $stop)
Assert-Blocked @($start, $adapter, ($dx.Replace('pid=7', 'pid=8')), $stop)
Assert-Blocked @(($start.Replace($commit, 'b' * 40)), $adapter, $dx, $stop)
Assert-Blocked @($start, $adapter, $dx, 'unix_ms=4 pid=7 shutdown result=error', $stop)
'Offline desktop log validation: 2 positive and 8 negative fixtures passed.'

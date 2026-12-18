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


# The PNG dimensions are physical render pixels, not the logical screen size.
$dpi = 'unix_ms=5 pid=7 gui_capture_geometry={"name":"agent-board.png","render_size_px":[1365,768],"screen_size_points":[910,512],"monitor_size_points":[910.6667,512],"native_pixels_per_point":1.5,"effective_pixels_per_point":1.5,"app_zoom_factor":1}'
$receipt = Get-CaptureGeometry @($dpi) 7 'agent-board.png' 1365 768
if ($receipt.native_pixels_per_point -ne 1.5 -or $receipt.screen_size_points[0] -ne 910) {
    throw 'Geometry evidence conflates logical and physical dimensions.'
}

function Assert-GeometryBlocked([string[]]$Lines, [int]$ExpectedWidth) {
    try { Get-CaptureGeometry $Lines 7 'agent-board.png' $ExpectedWidth 768 | Out-Null }
    catch { return }
    throw 'Invalid capture geometry was accepted.'
}
Assert-GeometryBlocked @($dpi) 1366
Assert-GeometryBlocked @(($dpi.Replace('pid=7', 'pid=8'))) 1365
Assert-GeometryBlocked @($dpi, $dpi) 1365
Assert-GeometryBlocked @(($dpi.Replace('"app_zoom_factor":1', '"app_zoom_factor":0'))) 1365
Assert-GeometryBlocked @(($dpi.Replace('"native_pixels_per_point":1.5', '"native_pixels_per_point":"1.5"'))) 1365
Assert-GeometryBlocked @(($dpi.Replace('[910.6667,512]', '[910.6667,-1]'))) 1365
'Capture geometry validation: 1 positive and 6 negative fixtures passed.'

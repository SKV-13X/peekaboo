# A picture of part of the real screen, in pixels:  screen.ps1 -Out a.png -X 1760 -Y 1140 -Width 800 -Height 300
param([Parameter(Mandatory)][string]$Out, [int]$X, [int]$Y, [int]$Width = 800, [int]$Height = 300)
Add-Type 'using System.Runtime.InteropServices; public class Dpi { [DllImport("user32.dll")] public static extern bool SetProcessDPIAware(); }'
[void][Dpi]::SetProcessDPIAware(); Add-Type -AssemblyName System.Drawing
$b = [System.Drawing.Bitmap]::new($Width, $Height); $g = [System.Drawing.Graphics]::FromImage($b)
$g.CopyFromScreen($X, $Y, 0, 0, $b.Size)
$b.Save($ExecutionContext.SessionState.Path.GetUnresolvedProviderPathFromPSPath($Out)); $g.Dispose(); $b.Dispose()

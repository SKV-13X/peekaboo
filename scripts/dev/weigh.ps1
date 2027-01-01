# CPU, memory and threads of a running copy:  weigh.ps1 [-Id 1234] [-Seconds 12]
param([int]$Id, [int]$Seconds = 12)
$p = if ($Id) { Get-Process -Id $Id } else { @(Get-Process peekaboo)[0] }
$a = $p.TotalProcessorTime; Start-Sleep $Seconds; $p.Refresh()
'{0} (pid {1})' -f $p.Path, $p.Id
'cpu {0:N3}% of one core | private {1:N1} MB | working set {2:N1} MB | threads {3}' -f (($p.TotalProcessorTime - $a).TotalMilliseconds / $Seconds / 10), ($p.PrivateMemorySize64 / 1MB), ($p.WorkingSet64 / 1MB), $p.Threads.Count

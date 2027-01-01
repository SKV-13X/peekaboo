# plays silence with made-up track details, so the media card has something to show
param([int]$secs=40, [string]$art="$PSScriptRoot\..\..\assets\AppIcon.png")
Add-Type -AssemblyName System.Runtime.WindowsRuntime
$dir=$env:TEMP
$wav="$dir\peekaboo-silence.wav"
if(-not (Test-Path $wav)){ $n=8000*200; $fs=[IO.File]::Create($wav); $w=New-Object IO.BinaryWriter $fs; $w.Write([Text.Encoding]::ASCII.GetBytes('RIFF'));$w.Write([int](36+$n*2));$w.Write([Text.Encoding]::ASCII.GetBytes('WAVEfmt '));$w.Write([int]16);$w.Write([int16]1);$w.Write([int16]1);$w.Write([int]8000);$w.Write([int]16000);$w.Write([int16]2);$w.Write([int16]16);$w.Write([Text.Encoding]::ASCII.GetBytes('data'));$w.Write([int]($n*2));$w.Write((New-Object byte[] ($n*2)));$w.Close() }
$null=[Windows.Media.Playback.MediaPlayer,Windows.Media,ContentType=WindowsRuntime]
$null=[Windows.Media.Core.MediaSource,Windows.Media,ContentType=WindowsRuntime]
$null=[Windows.Storage.Streams.RandomAccessStreamReference,Windows.Storage.Streams,ContentType=WindowsRuntime]
$null=[Windows.Storage.StorageFile,Windows.Storage,ContentType=WindowsRuntime]
$as=([System.WindowsRuntimeSystemExtensions].GetMethods()|?{$_.Name -eq 'AsTask' -and $_.GetParameters().Count -eq 1 -and $_.GetParameters()[0].ParameterType.Name -eq 'IAsyncOperation`1'})[0].MakeGenericMethod([Windows.Storage.StorageFile])
$t=$as.Invoke($null,@([Windows.Storage.StorageFile]::GetFileFromPathAsync((Resolve-Path $art).Path))); $t.Wait(); $cover=$t.Result
$t=$as.Invoke($null,@([Windows.Storage.StorageFile]::GetFileFromPathAsync($wav))); $t.Wait(); $file=$t.Result
$p=New-Object Windows.Media.Playback.MediaPlayer
$i=[Windows.Media.Playback.MediaPlaybackItem,Windows.Media,ContentType=WindowsRuntime]::new([Windows.Media.Core.MediaSource]::CreateFromStorageFile($file))
$d=$i.GetDisplayProperties(); $d.Type='Music'; $d.MusicProperties.Title='Midnight Letters'; $d.MusicProperties.Artist='The Paper Lanterns'; $d.MusicProperties.AlbumTitle='Slow Weather'; $d.Thumbnail=[Windows.Storage.Streams.RandomAccessStreamReference]::CreateFromFile($cover); $i.ApplyDisplayProperties($d)
$p.Volume=0; $p.Source=$i; $p.Play(); Start-Sleep $secs; $p.Pause(); $p.Dispose()

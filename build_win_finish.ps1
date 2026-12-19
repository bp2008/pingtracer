# The last step of build_win_release.cmd and build_win_debug.cmd: puts the built program (in Releases\intermediate) where
# it is run from, makes the release zip, and shows a colored banner that says how the build went.
#
# The program being replaced may be running: windows started from it, and the background service if it is installed
# from it.  Windows lock a running executable, so this lists them and offers to close them, replace the file and start
# them again (windows with the command lines they had, the service with Start-Service).  Declining (or no answer, when
# the script has no console to ask in) leaves the old file and ends with a warning; building again with no changes is
# then quick, and tries the copy again.  A copy that is already up to date is left alone, whatever runs it.
#
#   build_win_finish.ps1 -Built <intermediate exe> -Out <final exe> -Title <what was built> [-Zip <zip to make>]
#   build_win_finish.ps1 -Failed <message>     (only shows the failure banner)
#
# Exit code: 0 done, 2 built but not copied (a warning), 1 failed.

param(
	[string]$Built,
	[string]$Out,
	[string]$Title = 'PingTracer',
	[string]$Zip,
	[string]$Failed
)

$ErrorActionPreference = 'Stop'

function Show-Banner([string]$Kind, [string[]]$Lines)
{
	$colors = @{ success = @('Black', 'Green'); warning = @('Black', 'Yellow'); failure = @('White', 'DarkRed') }
	$fg, $bg = $colors[$Kind]
	$width = [Math]::Max(72, ($Lines | Measure-Object -Property Length -Maximum).Maximum + 6)
	Write-Host ''
	Write-Host (' ' * $width) -ForegroundColor $fg -BackgroundColor $bg
	foreach ($l in $Lines) { Write-Host ('   ' + $l).PadRight($width) -ForegroundColor $fg -BackgroundColor $bg }
	Write-Host (' ' * $width) -ForegroundColor $fg -BackgroundColor $bg
	Write-Host ''
}

if ($Failed)
{
	Show-Banner failure @('BUILD FAILED', $Failed, 'See the messages above.')
	exit 1
}

Add-Type -Namespace BuildWin -Name User32 -MemberDefinition @'
	public delegate bool EnumProc(System.IntPtr h, System.IntPtr l);
	[System.Runtime.InteropServices.DllImport("user32.dll")] public static extern bool EnumWindows(EnumProc cb, System.IntPtr l);
	[System.Runtime.InteropServices.DllImport("user32.dll")] public static extern uint GetWindowThreadProcessId(System.IntPtr h, out uint pid);
	[System.Runtime.InteropServices.DllImport("user32.dll")] public static extern bool IsWindowVisible(System.IntPtr h);
	[System.Runtime.InteropServices.DllImport("user32.dll", CharSet = System.Runtime.InteropServices.CharSet.Unicode)] public static extern int GetWindowText(System.IntPtr h, System.Text.StringBuilder s, int n);
	[System.Runtime.InteropServices.DllImport("user32.dll")] public static extern bool PostMessage(System.IntPtr h, uint m, System.IntPtr w, System.IntPtr l);
'@

$Built = [IO.Path]::GetFullPath($Built)
$Out = [IO.Path]::GetFullPath($Out)

function Test-SameFile([string]$A, [string]$B)
{
	if (-not (Test-Path -LiteralPath $B)) { return $false }
	if ((Get-Item -LiteralPath $A).Length -ne (Get-Item -LiteralPath $B).Length) { return $false }
	return (Get-FileHash -LiteralPath $A).Hash -eq (Get-FileHash -LiteralPath $B).Hash
}

# Copies, retrying for a few seconds (a process that just ended can hold the file a moment longer).  True if copied.
function Copy-Exe
{
	for ($i = 0; $i -lt 25; $i++)
	{
		try { Copy-Item -LiteralPath $Built -Destination $Out -Force; return $true }
		catch { Start-Sleep -Milliseconds 200 }
	}
	return $false
}

# The program's own windows (titled "PingTracer..."), for closing it the way a person would: it saves its data first.
function Get-ProgramWindows([uint32]$ProcessId)
{
	$found = New-Object System.Collections.Generic.List[System.IntPtr]
	$cb = [BuildWin.User32+EnumProc]{
		param($h, $l)
		$p = [uint32]0
		[void][BuildWin.User32]::GetWindowThreadProcessId($h, [ref]$p)
		if ($p -eq $ProcessId -and [BuildWin.User32]::IsWindowVisible($h))
		{
			$sb = New-Object System.Text.StringBuilder 256
			[void][BuildWin.User32]::GetWindowText($h, $sb, 256)
			if ($sb.ToString() -like 'PingTracer*') { $found.Add($h) }
		}
		return $true
	}
	[void][BuildWin.User32]::EnumWindows($cb, [IntPtr]::Zero)
	return ,$found
}

# The arguments of a command line (what follows the executable, quoted or not).
function Get-Arguments([string]$CommandLine)
{
	if (-not $CommandLine) { return '' }
	$c = $CommandLine.TrimStart()
	if ($c.StartsWith('"')) { $end = $c.IndexOf('"', 1); $rest = if ($end -lt 0) { '' } else { $c.Substring($end + 1) } }
	else { $end = $c.IndexOf(' '); $rest = if ($end -lt 0) { '' } else { $c.Substring($end) } }
	return $rest.Trim()
}

function Get-ServiceExe([string]$PathName)
{
	$p = $PathName.Trim()
	if ($p.StartsWith('"')) { return $p.Substring(1, $p.IndexOf('"', 1) - 1) }
	$i = $p.IndexOf('.exe', [StringComparison]::OrdinalIgnoreCase)
	if ($i -ge 0) { return $p.Substring(0, $i + 4) }
	return $p
}

$built_size = '{0:N1} MB' -f ((Get-Item -LiteralPath $Built).Length / 1MB)
$warnings = @()

# ----- The release zip (made from the intermediate file, so it does not wait for the copy) -----
if ($Zip)
{
	$Zip = [IO.Path]::GetFullPath($Zip)
	[void](New-Item -ItemType Directory -Force -Path (Split-Path $Zip))
	if (Test-Path -LiteralPath $Zip) { Remove-Item -LiteralPath $Zip -Force }
	Add-Type -AssemblyName System.IO.Compression, System.IO.Compression.FileSystem
	$archive = [IO.Compression.ZipFile]::Open($Zip, [IO.Compression.ZipArchiveMode]::Create)
	try { [void][IO.Compression.ZipFileExtensions]::CreateEntryFromFile($archive, $Built, (Split-Path $Out -Leaf), [IO.Compression.CompressionLevel]::Optimal) }
	finally { $archive.Dispose() }
}

# ----- Putting the program in place -----
[void](New-Item -ItemType Directory -Force -Path (Split-Path $Out))
$copied = $false
if (Test-SameFile $Built $Out)
{
	Write-Host "$Out is already up to date."
	$copied = $true
}
else
{
	# What runs the file being replaced.
	$name = Split-Path $Out -Leaf
	$windows = @(Get-CimInstance Win32_Process -Filter "Name='$name'" | Where-Object { $_.ExecutablePath -and ([IO.Path]::GetFullPath($_.ExecutablePath) -ieq $Out) })
	$service = Get-CimInstance Win32_Service | Where-Object {
		if (-not $_.PathName -or $_.State -eq 'Stopped') { return $false }
		try { return [IO.Path]::GetFullPath((Get-ServiceExe $_.PathName)) -ieq $Out } catch { return $false }
	} | Select-Object -First 1
	$windows = @($windows | Where-Object { -not $service -or $_.ProcessId -ne $service.ProcessId })

	if ($windows.Count -eq 0 -and -not $service) { $copied = Copy-Exe }
	else
	{
		Write-Host ''
		Write-Host "  $Out is in use by:" -ForegroundColor Yellow
		foreach ($w in $windows)
		{
			$a = Get-Arguments $w.CommandLine
			Write-Host ("    PingTracer window, process {0}{1}" -f $w.ProcessId, $(if ($a) { "  ($a)" } else { '' })) -ForegroundColor Yellow
		}
		if ($service) { Write-Host "    the $($service.Name) service" -ForegroundColor Yellow }
		Write-Host ''
		Write-Host '  Close them, replace the file and start them again? [Y/n] ' -ForegroundColor Black -BackgroundColor Yellow -NoNewline
		$answer = $null
		try { $answer = [Console]::In.ReadLine() } catch { }
		Write-Host ''
		if ($null -eq $answer) { Write-Host '  (No answer: nothing to read input from.)' }
		elseif ($answer.Trim() -eq '' -or $answer.Trim() -match '^[Yy]') {
			# Close the windows (each saves its data as it closes), then stop the service.
			$closed = @()
			foreach ($w in $windows)
			{
				$hs = Get-ProgramWindows $w.ProcessId
				if ($hs.Count -eq 0) { $warnings += "Process $($w.ProcessId) has no PingTracer window to close; close it yourself."; continue }
				foreach ($h in $hs) { [void][BuildWin.User32]::PostMessage($h, 0x0010, [IntPtr]::Zero, [IntPtr]::Zero) } # WM_CLOSE
				$closed += $w
			}
			foreach ($w in $closed)
			{
				Write-Host "  Closing process $($w.ProcessId)..."
				try { Wait-Process -Id $w.ProcessId -Timeout 30 -ErrorAction Stop } catch { }
				if (Get-Process -Id $w.ProcessId -ErrorAction SilentlyContinue) { $warnings += "Process $($w.ProcessId) did not close within 30 seconds." }
			}
			$service_stopped = $false
			if ($service)
			{
				Write-Host "  Stopping the $($service.Name) service..."
				try { Stop-Service -Name $service.Name -ErrorAction Stop; $service_stopped = $true }
				catch { $warnings += "Could not stop the $($service.Name) service: $($_.Exception.Message)" }
			}

			$copied = Copy-Exe
			if ($copied) { Write-Host "  Replaced $Out." }

			# Start again what was stopped (with the old file if the copy failed).
			if ($service_stopped)
			{
				Write-Host "  Starting the $($service.Name) service..."
				try { Start-Service -Name $service.Name -ErrorAction Stop }
				catch { $warnings += "Could not start the $($service.Name) service again: $($_.Exception.Message)" }
			}
			foreach ($w in $closed)
			{
				if (Get-Process -Id $w.ProcessId -ErrorAction SilentlyContinue) { continue }
				$a = Get-Arguments $w.CommandLine
				Write-Host "  Starting PingTracer$(if ($a) { " $a" })..."
				if ($a) { Start-Process -FilePath $Out -ArgumentList $a -WorkingDirectory (Split-Path $Out) }
				else { Start-Process -FilePath $Out -WorkingDirectory (Split-Path $Out) }
			}
		}
	}
}

# ----- How it went -----
$lines = @()
if ($copied)
{
	$lines += "BUILD SUCCEEDED: $Title ($built_size)"
	$lines += $Out
}
else
{
	$lines += "BUILT, BUT NOT COPIED: $Title ($built_size)"
	$lines += "$Out is in use, so it is still the old program."
	$lines += "The new one is $Built."
	$lines += 'Build again (it takes seconds when nothing changed) to try the copy again.'
}
if ($Zip) { $lines += $Zip }
$lines += $warnings
if ($copied -and $warnings.Count -eq 0) { Show-Banner success $lines; exit 0 }
Show-Banner warning $lines
exit 2

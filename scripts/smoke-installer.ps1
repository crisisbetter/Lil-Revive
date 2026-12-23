# Installs REVIVE for the current user, opens its window, takes a screenshot and uninstalls it.
param([Parameter(Mandatory)][string]$Setup, [string]$Screenshot = "window.png")
$ErrorActionPreference = "Stop"
$dir = Join-Path $env:LOCALAPPDATA "REVIVE"
$exe = Join-Path $dir "revive.exe"

$p = Start-Process $Setup "/S" -Wait -PassThru
if ($p.ExitCode -ne 0) { throw "installer exit code $($p.ExitCode)" }
if (-not (Test-Path $exe)) { throw "not installed: $exe" }

$app = Start-Process $exe -PassThru
Start-Sleep 20
$app.Refresh()
Add-Type -AssemblyName System.Windows.Forms, System.Drawing
$b = [System.Windows.Forms.Screen]::PrimaryScreen.Bounds
$bmp = New-Object System.Drawing.Bitmap $b.Width, $b.Height
[System.Drawing.Graphics]::FromImage($bmp).CopyFromScreen($b.Location, [System.Drawing.Point]::Empty, $b.Size)
$bmp.Save((Join-Path (Get-Location) $Screenshot))
if ($app.HasExited) { throw "the program ended with code $($app.ExitCode)" }
"window: '$($app.MainWindowTitle)', responding: $($app.Responding)"
if ($app.MainWindowTitle -ne "REVIVE" -or -not $app.Responding) { throw "no working REVIVE window" }
$web = Get-CimInstance Win32_Process -Filter "ParentProcessId=$($app.Id) AND Name='msedgewebview2.exe'"
if (-not $web) { throw "WebView2 did not start" }

[void]$app.CloseMainWindow()
if (-not $app.WaitForExit(15000)) { throw "the window did not close" }

Start-Process (Join-Path $dir "uninstall.exe") "/S" -Wait
for ($i = 0; (Test-Path $exe) -and $i -lt 30; $i++) { Start-Sleep 1 }
if (Test-Path $exe) { throw "uninstall left $exe" }
"installed, opened, closed and uninstalled"

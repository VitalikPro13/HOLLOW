# The gate's motion source (from the p152 rig): a 1280x720 top-left window that
# repaints every timer tick (~64 Hz) with a sweeping bar, a bouncing box and a
# frame counter, so a shared screen changes on every captured frame. Ends after
# $Seconds or with its parent app. Writes its frame count to $Mark every 60
# frames: the journey's proof that the window ran (a missing helper fails silently).
# -Listed shows it in the taskbar, so a window share's picker lists it (a tool
# window is never offered).
param([int]$Seconds = 900, [string]$Mark = '', [switch]$Listed)
# Never hold the peer's out folder (the spawn's cwd): the next onboard deletes it.
[Environment]::CurrentDirectory = $env:TEMP
Set-Location $env:TEMP
$parent = (Get-CimInstance Win32_Process -Filter "ProcessId=$PID").ParentProcessId
Add-Type -AssemblyName System.Windows.Forms
Add-Type -AssemblyName System.Drawing

$form = New-Object System.Windows.Forms.Form
$form.Text = 'gate motion'
$form.FormBorderStyle = 'None'
$form.StartPosition = 'Manual'
$form.Location = New-Object System.Drawing.Point(0, 0)
$form.Size = New-Object System.Drawing.Size(1280, 720)
$form.TopMost = $true
$form.ShowInTaskbar = [bool]$Listed
$form.BackColor = [System.Drawing.Color]::Black
$prop = $form.GetType().GetProperty('DoubleBuffered', [System.Reflection.BindingFlags]'Instance,NonPublic')
$prop.SetValue($form, $true, $null)

$script:n = 0
$start = Get-Date
$font = New-Object System.Drawing.Font('Consolas', 48)
$form.Add_Paint({
    param($s, $e)
    $g = $e.Graphics
    $w = $form.ClientSize.Width; $h = $form.ClientSize.Height
    $x = ($script:n * 12) % $w
    $g.FillRectangle([System.Drawing.Brushes]::White, $x, 0, 40, $h)
    $bx = [int](($w - 200) * (0.5 + 0.5 * [Math]::Sin($script:n / 20.0)))
    $by = [int](($h - 200) * (0.5 + 0.5 * [Math]::Cos($script:n / 13.0)))
    $g.FillRectangle([System.Drawing.Brushes]::OrangeRed, $bx, $by, 200, 200)
    $g.DrawString("frame $($script:n)", $font, [System.Drawing.Brushes]::LimeGreen, 40, 40)
})
$timer = New-Object System.Windows.Forms.Timer
$timer.Interval = 15
$timer.Add_Tick({
    $script:n++
    $form.Invalidate()
    if (((Get-Date) - $start).TotalSeconds -gt $Seconds) { $form.Close() }
    if ($script:n % 60 -eq 0) {
        if ($Mark) { try { [IO.File]::WriteAllText($Mark, "$($script:n)") } catch {} }
        if (-not (Get-Process -Id $parent -ErrorAction SilentlyContinue)) { $form.Close() }
    }
})
$timer.Start()
[System.Windows.Forms.Application]::Run($form)

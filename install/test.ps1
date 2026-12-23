# Tests install.ps1 with made-up archives, in folders of its own:
#
#   powershell -NoProfile -ExecutionPolicy Bypass -File install\test.ps1
#   pwsh -NoProfile -File install/test.ps1
#
# Nothing of the user is changed: the copy that is tried here has another key of the registry in place of the one with the
# user's PATH. The real archives, and the real key, are tried in .github/workflows/release.yml.
#
# Each case is a new PowerShell of the kind that runs this, in which scripts aren't allowed to run: the setting Windows comes
# with. What the script prints is compared with brand/install/installer-output.txt.

$ErrorActionPreference = 'Stop'
Add-Type -AssemblyName System.IO.Compression.FileSystem
$shell = (Get-Process -Id $PID).Path
$work = Join-Path ([IO.Path]::GetTempPath()) "tapeh-test-$PID"
$key = "Software\tapeh-install-test-$PID"
$script:failed = 0

function Fail([string]$what) { $script:failed++; Write-Host "FAILED $what" }
function Same([string]$what, $expected, $got) {
    if ("$expected" -cne "$got") { Fail $what; Write-Host "--- expected`n$expected`n--- got`n$got`n---" }
}
function Has([string]$what, [string]$part, [string]$text) {
    if (-not $text.Contains($part)) { Fail "${what}: no `"$part`" in"; Write-Host $text }
}
function Lines([string]$text) { $text.Replace("`r`n", "`n").Trim("`n") }
# One of the texts in installer-output.txt, by its number
function Text([int]$number) {
    $all = Lines ([IO.File]::ReadAllText("$PSScriptRoot\..\brand\install\installer-output.txt"))
    Lines ([regex]::Match($all, "(?ms)^== $number\. [^\n]*\n(.*?)(?=^== |\z)").Groups[1].Value)
}

function New-Release([string]$folder, [string]$version) {
    $name = "tapeh-$version-windows-x64"
    $null = New-Item -ItemType Directory "$work\$name\$name", $folder
    foreach ($f in 'tapeh.exe', 'tapeh-plugin-host.exe', 'README.md', 'LICENSE', 'THIRD-PARTY-LICENSES.txt') {
        [IO.File]::WriteAllText("$work\$name\$name\$f", "$f of $version")
    }
    [IO.Compression.ZipFile]::CreateFromDirectory("$work\$name", "$folder\$name.zip")
    $sum = (Get-FileHash "$folder\$name.zip").Hash.ToLower()
    [IO.File]::WriteAllText("$folder\SHA256SUMS", "$('0' * 64)  tapeh-$version-linux-x64.tar.gz`n$sum  $name.zip`n")
}

# A user who has nothing yet. The name is one that PowerShell's own commands take for a pattern.
function New-User([string]$name) {
    $script:user = "$work\$name\someone's [PC]"
    $script:folder = "$user\Programs\tapeh"
    $null = [IO.Directory]::CreateDirectory($user)
    Set-UserPath '%USERPROFILE%\bin;D:\tools' 'ExpandString'
    $script:from = ([uri]"$work\release").AbsoluteUri
    $script:variables = @{}
    $script:path = "$env:SystemRoot\System32;$env:SystemRoot"
    $script:program = $shell
}
function Set-UserPath([string]$value, [string]$kind) {
    [Microsoft.Win32.Registry]::CurrentUser.DeleteSubKeyTree($key, $false)
    $k = [Microsoft.Win32.Registry]::CurrentUser.CreateSubKey($key)
    if ($kind) { $k.SetValue('Path', $value, $kind) }
    $k.Dispose()
}
function Get-UserPath {
    $k = [Microsoft.Win32.Registry]::CurrentUser.OpenSubKey($key)
    "$($k.GetValueKind('Path')) $($k.GetValue('Path', '', 'DoNotExpandEnvironmentNames'))"
    $k.Dispose()
}

# The script as a user starts it, with irm | iex. $before and $after are more commands in the same window.
function Run([string]$before, [string]$after) {
    $start = New-Object Diagnostics.ProcessStartInfo $program
    $command = "$before; Get-Content -Raw -LiteralPath '$work\install.ps1' | iex; $after"
    $start.Arguments = '-NoProfile -NonInteractive -OutputFormat Text -ExecutionPolicy Restricted -EncodedCommand ' +
        [Convert]::ToBase64String([Text.Encoding]::Unicode.GetBytes($command))
    $start.UseShellExecute = $false
    $start.RedirectStandardOutput = $start.RedirectStandardError = $true
    $usual = @{ LOCALAPPDATA = $user; TEMP = "$work\tmp"; TMP = "$work\tmp"; Path = $path; TAPEH_INSTALL_FROM = $from }
    foreach ($set in $usual, $variables) { foreach ($n in $set.Keys) { $start.EnvironmentVariables[$n] = $set[$n] } }
    $p = [Diagnostics.Process]::Start($start)
    $errors = $p.StandardError.ReadToEndAsync()
    $script:out = Lines $p.StandardOutput.ReadToEnd()
    # without the colours, and in one line: both kinds break them to the width of a window that isn't there
    $script:err = $errors.Result -replace '\x1b\[[0-9;]*m', '' -replace '\s*\r?\n\s*\|?\s*', ' '
    $p.WaitForExit()
    $script:code = $p.ExitCode
    # PowerShell itself makes files with other names there
    $left = Get-ChildItem "$work\tmp" -Filter 'tapeh-*'
    if ($left) { Fail "left behind: $left" }
}
function Installed { if (Test-Path -LiteralPath "$folder\tapeh.exe") { [IO.File]::ReadAllText("$folder\tapeh.exe") } }
function Untouched([string]$what) {
    if ([IO.Directory]::Exists("$user\Programs")) { Fail "${what}: made a folder" }
    Same "${what}: the PATH" 'ExpandString %USERPROFILE%\bin;D:\tools' (Get-UserPath)
}

try {
    $null = New-Item -ItemType Directory "$work\tmp"
    $source = [IO.File]::ReadAllText("$PSScriptRoot\install.ps1")
    $ours = $source
    foreach ($change in @("CreateSubKey('Environment')", "CreateSubKey('$key')"), @("'TAPEH_INSTALLER', `$null, 'User'", "'TAPEH_INSTALLER', `$null, 'Process'")) {
        if (-not $ours.Contains($change[0])) { throw "install.ps1 has no $($change[0]) now: this test could change the user's own settings." }
        $ours = $ours.Replace($change[0], $change[1])
    }
    [IO.File]::WriteAllText("$work\install.ps1", $ours)
    if ($source -cmatch '[^\t\r\n -~]') { Fail 'install.ps1 is not ASCII' }

    New-Release "$work\release" '0.1.0'
    New-Release "$work\newer" '0.2.0'
    New-Release "$work\damaged" '0.3.0'
    [IO.File]::AppendAllText("$work\damaged\tapeh-0.3.0-windows-x64.zip", 'more')
    $null = New-Item -ItemType Directory "$work\others"
    [IO.File]::WriteAllText("$work\others\SHA256SUMS", "$('0' * 64)  tapeh-0.1.0-linux-x64.tar.gz`n")

    New-User 'new'
    # the last two lines: what is left behind in the window, and what was added to the window's PATH
    Run '$path = $env:Path; $old = $null; $old = (Get-Variable).Name + (Get-ChildItem function:).Name' `
        '"left: " + ((Get-Variable).Name + (Get-ChildItem function:).Name | Where-Object { $_ -notin $old }) + $ErrorActionPreference; $env:Path.Replace($path, "")'
    $all = $out -split "`n"
    Same 'it worked' "0`n$((Text 2).Replace('C:\Users\<you>\AppData\Local', $user))" "$code`n$(($all | Select-Object -SkipLast 2) -join "`n")"
    Same 'nothing stays in the window' 'left: Continue' $all[-2]
    Same "the window's PATH" ";$folder" $all[-1]
    # Windows PowerShell also writes its progress there, as XML
    Same 'no errors' '' ($err -replace '#< CLIXML|<Objs (?!.*S="Error").*</Objs>|\s', '')
    Same 'the files' 'LICENSE README.md tapeh-plugin-host.exe tapeh.exe THIRD-PARTY-LICENSES.txt' `
        ([string[]](Get-ChildItem -LiteralPath $folder -Force).Name -join ' ')
    Same 'the program' 'tapeh.exe of 0.1.0' (Installed)
    Same "the user's PATH, not filled in" "ExpandString %USERPROFILE%\bin;D:\tools;$folder" (Get-UserPath)

    $from = ([uri]"$work\newer").AbsoluteUri
    Run
    Same 'an update' '0 tapeh.exe of 0.2.0' "$code $(Installed)"
    Has 'an update' '|4 That folder is on the PATH of your user already.' $out
    Same 'an update: the PATH' "ExpandString %USERPROFILE%\bin;D:\tools;$folder" (Get-UserPath)

    # a program that runs can't be replaced
    Copy-Item "$env:SystemRoot\System32\PING.EXE" "$work\ping.exe"
    foreach ($name in 'tapeh.exe', 'tapeh-plugin-host.exe') {
        [IO.File]::Copy("$work\ping.exe", "$folder\$name", $true)
        $ping = New-Object Diagnostics.ProcessStartInfo "$folder\$name", '-n 60 127.0.0.1'
        $ping.UseShellExecute = $false
        $ping.RedirectStandardOutput = $true
        $running = [Diagnostics.Process]::Start($ping)
        try { Run } finally { $running.Kill(); $running.WaitForExit() }
        Same "$name runs" 1 $code
        Has "$name runs" "$name can't be replaced. It is probably running:" $out
        Has "$name runs" 'Stopped. Nothing was installed, and nothing on this computer was changed.' $err
        Same "$name runs: the rest stays" 'README.md of 0.2.0' ([IO.File]::ReadAllText("$folder\README.md"))
        Run
        Same "$name ran" "0 tapeh.exe of 0.2.0" "$code $(Installed)"
    }

    $from = ([uri]"$work\damaged").AbsoluteUri
    Run
    Same 'a damaged download' '1 tapeh.exe of 0.2.0' "$code $(Installed)"
    Has 'a damaged download' "its checksum isn't the one that was published. Try again." $out

    New-User 'on the PATH'
    foreach ($p in @("$folder\", 'ExpandString'), @("D:\tools;`"$($folder.ToUpper())`";", 'String'), @('%LOCALAPPDATA%\Programs\tapeh', 'ExpandString')) {
        Set-UserPath @p
        Run
        Same "on the PATH as $p" "$($p[1]) $($p[0])" (Get-UserPath)
    }

    New-User 'a PATH that ends in ;'
    Set-UserPath 'D:\tools;' 'String'
    Run
    Same 'a PATH that ends in ;' "String D:\tools;$folder" (Get-UserPath)

    New-User 'no PATH'
    Set-UserPath
    Run
    Same 'no PATH' "ExpandString $folder" (Get-UserPath)

    New-User 'another tapeh'
    $null = New-Item -ItemType Directory "$work\old"
    Copy-Item "$work\ping.exe" "$work\old\tapeh.exe"
    $path = "$work\old;$path"
    Run
    Has 'another tapeh' "|  But another tapeh comes before it, and is the one that starts:`n|  $work\old\tapeh.exe" $out

    New-User 'ARM'
    $variables = @{ PROCESSOR_ARCHITECTURE = 'ARM64' }
    Run
    Same 'ARM' "1`n|1 This is Windows on ARM64. There are no programs for it." "$code`n$(($out -split "`n")[2])"
    Has 'ARM' 'Stopped. Nothing was downloaded, and nothing on this computer was changed.' $err
    Untouched 'ARM'

    New-User 'no release'
    $from = ([uri]"$work\nothing").AbsoluteUri
    Run 'try {' '} catch { "caught: $_" }; "still open"'
    Has 'no release' "Couldn't download $from/SHA256SUMS" $out
    Has 'no release' "caught: Stopped. Nothing was installed, and nothing on this computer was changed.`nstill open" $out
    Untouched 'no release'

    New-User 'others only'
    $from = ([uri]"$work\others").AbsoluteUri
    Run
    Same 'a release without Windows' 1 $code
    Has 'a release without Windows' 'The latest release has no archive for Windows on x86-64.' $out
    Untouched 'a release without Windows'

    New-User 'no temporary folder'
    $variables = @{ TMP = "$work\install.ps1"; TEMP = "$work\install.ps1" }
    Run
    Same 'no temporary folder' 1 $code
    Has 'no temporary folder' "Couldn't make a temporary folder." $out
    Untouched 'no temporary folder'

    New-User 'a file in the way'
    [IO.File]::WriteAllText("$user\Programs", '')
    Run
    Same 'a file in the way' 1 $code
    Has 'a file in the way' "Couldn't write to $folder" $out
    Has 'a file in the way' 'Stopped. No program was installed or replaced.' $err

    New-User 'no room for the new ones'
    Run
    $null = [IO.Directory]::CreateDirectory("$folder\README.md.new")
    $from = ([uri]"$work\newer").AbsoluteUri
    Run
    Same 'no room: the old ones stay' '1 tapeh.exe of 0.1.0' "$code $(Installed)"
    Has 'no room' 'Stopped. No program was installed or replaced.' $err
    Same 'no room: nothing left behind' 'README.md.new' ((Get-ChildItem -LiteralPath $folder -Filter '*.new').Name -join ' ')

    New-User 'Constrained Language Mode'
    Run '$ExecutionContext.SessionState.LanguageMode = "ConstrainedLanguage"'
    Same 'Constrained Language Mode' 1 $code
    Has 'Constrained Language Mode' 'PowerShell is in ConstrainedLanguage mode here' $out
    Has 'Constrained Language Mode' 'Stopped. Nothing was installed' $err
    Untouched 'Constrained Language Mode'

    # cases above print every line there is, but the paths are longer here than elsewhere
    foreach ($m in [regex]::Matches($source, '(?<=(Write-Line|Stop-Here|^ +) *["''])[^"'']{81,}', 'Multiline')) {
        if ($m.Value -notmatch 'cargo install') { Fail "a line of more than 80 columns: $($m.Value)" }
    }

    if ($PSVersionTable.PSVersion.Major -eq 5) {
        New-User '32 bits'
        $program = "$env:SystemRoot\SysWOW64\WindowsPowerShell\v1.0\powershell.exe"
        Run
        Same 'a 32-bit PowerShell' '0 tapeh.exe of 0.1.0' "$code $(Installed)"
    }

    # both kinds of line ends, because git may have changed them
    New-User 'line ends'
    $lf = $ours.Replace("`r`n", "`n")
    foreach ($ends in $lf, $lf.Replace("`n", "`r`n")) {
        [IO.File]::WriteAllText("$work\install.ps1", $ends)
        Run
        Same 'line ends' 0 $code
    }

    # a download that breaks off
    New-User 'half a script'
    [IO.File]::WriteAllText("$work\install.ps1", $lf.Substring(0, $lf.LastIndexOf('}')))
    Run
    Same 'half a script' '1 ' "$code $out"
    Untouched 'half a script'
}
finally {
    [Microsoft.Win32.Registry]::CurrentUser.DeleteSubKeyTree($key, $false)
    [IO.Directory]::Delete($work, $true)
}
if ($failed) { throw "$failed failed" }
Write-Host "all fine in PowerShell $($PSVersionTable.PSVersion)"

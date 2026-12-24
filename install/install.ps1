# Installs tapehand on Windows, or updates it. In PowerShell:
#
#   irm https://tapehand.sh/install.ps1 | iex
#
# It does four things, and prints each with its number:
#   1  looks at your system
#   2  downloads one archive from the latest release on GitHub, and compares its SHA-256 with the one published there
#   3  copies tapeh.exe, tapeh-plugin-host.exe, the README and the licences to %LOCALAPPDATA%\Programs\tapeh
#   4  adds that folder to the PATH of your user, if it isn't there yet
# It never asks for more rights than you have. To undo it, delete that folder, and take it out of your PATH.
#
# $env:TAPEH_INSTALL_FROM is another address that has the archives and SHA256SUMS, such as that of one release:
#   https://github.com/captured-ventures/tapehand/releases/download/v<version>
#
# For people who change this: it runs inside the user's own window. So everything is in one block, which leaves no variables
# or settings behind, and nothing calls exit, which would close the window. It has to work in Windows PowerShell 5.1, also where
# scripts aren't allowed to run. There, commands that are scripts themselves are missing, such as Expand-Archive and
# Get-FileHash. What it prints is in brand/install/installer-output.txt, in ASCII. install/test.ps1 tests it.

& {
    $ErrorActionPreference = 'Stop'

    # The names have a hyphen, because an alias of the user would win over a function: "say" is one that people have.
    function Write-Line([string]$text) { Write-Host $text }

    # One line each. The last one says what was changed. It is thrown, so that whoever started this can tell that it failed.
    function Stop-Here([string[]]$text) {
        Write-Line ''
        $text | Select-Object -SkipLast 1 | ForEach-Object { Write-Line $_ }
        throw $text[-1]
    }

    function Get-File([string]$address, [string]$file) {
        # piece by piece, because Ctrl+C only works between two commands
        $client = New-Object Net.WebClient
        $in = $out = $null
        try {
            $in = $client.OpenRead($address)
            $out = [IO.File]::Create($file)
            $bytes = New-Object byte[] 65536
            while (($n = $in.Read($bytes, 0, $bytes.Length)) -gt 0) { $out.Write($bytes, 0, $n) }
        }
        catch { Stop-Here "Couldn't download $address", $_.Exception.GetBaseException().Message, "Stopped. $unchanged" }
        finally { foreach ($open in $out, $in, $client) { if ($open) { $open.Dispose() } } }
    }

    function Get-Sha256([string]$file) {
        $sha = [Security.Cryptography.SHA256]::Create()
        $stream = [IO.File]::OpenRead($file)
        try { [BitConverter]::ToString($sha.ComputeHash($stream)).Replace('-', '') } finally { $stream.Dispose() }
    }

    # Whether a PATH has our folder, however it is written there
    function Test-HasFolder([string]$path) {
        @($path -split ';' | ForEach-Object { [Environment]::ExpandEnvironmentVariables($_).Trim('"').TrimEnd('\') }) -contains $folder
    }

    $from = 'https://github.com/captured-ventures/tapehand/releases/latest/download'
    if ($env:TAPEH_INSTALL_FROM) { $from = $env:TAPEH_INSTALL_FROM.TrimEnd('/') }
    $unchanged = 'Nothing was installed, and nothing on this computer was changed.'
    $programs = 'tapeh-plugin-host.exe', 'tapeh.exe'
    $texts = 'README.md', 'LICENSE', 'THIRD-PARTY-LICENSES.txt'

    Write-Line 'Installing tapehand'
    Write-Line ''

    # 1
    if ($PSVersionTable.PSEdition -eq 'Core' -and -not $IsWindows) {
        Write-Line "|1 This isn't Windows. macOS and Linux have their own script."
        Stop-Here 'Run this in a terminal instead:', '  curl -fsSL https://tapehand.sh/install.sh | sh', '',
            'Stopped. Nothing was downloaded, and nothing on this computer was changed.'
    }
    $cpu = $env:PROCESSOR_ARCHITECTURE
    if ($env:PROCESSOR_ARCHITEW6432) { $cpu = $env:PROCESSOR_ARCHITEW6432 }     # what a 32-bit PowerShell is told about a 64-bit Windows
    if ($cpu -ne 'AMD64') {
        Write-Line "|1 This is Windows on $cpu. There are no programs for it."
        Write-Line '|  There are for macOS on Apple silicon, and Windows and Linux on x86-64.'
        Stop-Here "You can build tapehand from source, but it hasn't been tested on this system.",
            "That takes a current stable Rust (https://rustup.rs) with Visual Studio's C++ build",
            'tools, and a few minutes:',
            '  cargo install --locked --git https://github.com/captured-ventures/tapehand tapehand-cli tapehand-plugin-host', '',
            'Stopped. Nothing was downloaded, and nothing on this computer was changed.'
    }
    $mode = $ExecutionContext.SessionState.LanguageMode
    if ($mode -ne 'FullLanguage') {
        Stop-Here "PowerShell is in $mode mode here,", "which doesn't allow what this script does.", "Stopped. $unchanged"
    }
    if (-not $env:LOCALAPPDATA) { Stop-Here "LOCALAPPDATA isn't set, so there is no place to install to.", "Stopped. $unchanged" }
    $folder = Join-Path $env:LOCALAPPDATA 'Programs\tapeh'
    Write-Line '|1 This is Windows on x86-64. There are programs for it.'

    $tmp = Join-Path ([IO.Path]::GetTempPath()) ('tapeh-' + [guid]::NewGuid())
    $tls = [Net.ServicePointManager]::SecurityProtocol
    try {
        try { [void][IO.Directory]::CreateDirectory($tmp) }
        catch { Stop-Here "Couldn't make a temporary folder.", $_.Exception.GetBaseException().Message, "Stopped. $unchanged" }
        # GitHub wants TLS 1.2. 0 leaves the choice to Windows, which is right on all but old ones.
        if ([int]$tls -ne 0) { [Net.ServicePointManager]::SecurityProtocol = $tls -bor [Net.SecurityProtocolType]::Tls12 }

        # 2. The list of checksums also says which version is the latest: the archives have it in their names.
        Get-File "$from/SHA256SUMS" "$tmp\SHA256SUMS"
        $line = [IO.File]::ReadAllLines("$tmp\SHA256SUMS") -match '^[0-9a-f]{64} [ *]tapeh-[^/\\]+-windows-x64\.zip$' | Select-Object -Last 1
        if (-not $line) { Stop-Here 'The latest release has no archive for Windows on x86-64.', "Stopped. $unchanged" }
        $published, $archive = $line.Substring(0, 64), $line.Substring(66)
        Get-File "$from/$archive" "$tmp\archive.zip"
        if ((Get-Sha256 "$tmp\archive.zip") -ne $published) {
            Stop-Here "$archive is damaged:", "its checksum isn't the one that was published. Try again.", "Stopped. $unchanged"
        }
        Write-Line "|2 Downloaded $archive. Its checksum is right."

        # 3
        try {
            Add-Type -AssemblyName System.IO.Compression.FileSystem
            [IO.Compression.ZipFile]::ExtractToDirectory("$tmp\archive.zip", $tmp)
            $new = Join-Path $tmp ([IO.Path]::GetFileNameWithoutExtension($archive))
            foreach ($f in $programs + $texts) { if (-not [IO.File]::Exists("$new\$f")) { throw "It has no $f." } }
        }
        catch { Stop-Here "Couldn't unpack $archive.", $_.Exception.GetBaseException().Message, "Stopped. $unchanged" }
        # Windows doesn't let anyone replace a program that is running, and the two have to be of the same version.
        foreach ($f in $programs) {
            if ([IO.File]::Exists("$folder\$f")) {
                try { [IO.File]::Open("$folder\$f", 'Open', 'ReadWrite', 'None').Dispose() }
                catch {
                    Stop-Here "$f can't be replaced. It is probably running:", 'quit what uses it, such as Claude Code, and run this again.', "Stopped. $unchanged"
                }
            }
        }
        # First everything under another name, so that a full disk leaves the old programs whole.
        $replacing = $false
        try {
            [void][IO.Directory]::CreateDirectory($folder)
            foreach ($f in $programs + $texts) { [IO.File]::Copy("$new\$f", "$folder\$f.new", $true) }
            $replacing = $true
            foreach ($f in $programs + $texts) {
                [IO.File]::Delete("$folder\$f")
                [IO.File]::Move("$folder\$f.new", "$folder\$f")
            }
        }
        catch {
            $changed = 'No program was installed or replaced.'
            if ($replacing) { $changed = 'Run this again: the files there may not fit together.' }
            Stop-Here "Couldn't write to $folder", $_.Exception.GetBaseException().Message, "Stopped. $changed"
        }
        finally { foreach ($f in $programs + $texts) { try { [IO.File]::Delete("$folder\$f.new") } catch { } } }
        Write-Line '|3 Copied tapeh.exe, tapeh-plugin-host.exe, the README and the licences to'
        Write-Line "|  $folder"
    }
    finally {
        [Net.ServicePointManager]::SecurityProtocol = $tls
        # a virus scanner may still be reading there, which is no reason to stop
        try { [IO.Directory]::Delete($tmp, $true) } catch { }
    }

    # 4. Straight from the registry, because the usual way gives a PATH back with every %NAME% in it filled in, for good.
    try {
        $key = [Microsoft.Win32.Registry]::CurrentUser.CreateSubKey('Environment')
        try {
            $path = [string]$key.GetValue('Path', '', 'DoNotExpandEnvironmentNames')
            if (Test-HasFolder $path) { Write-Line '|4 That folder is on the PATH of your user already.' }
            else {
                $kind = 'ExpandString'
                if ($key.GetValueNames() -contains 'Path') { $kind = $key.GetValueKind('Path') }
                $key.SetValue('Path', "$($path.TrimEnd(';'));$folder".TrimStart(';'), $kind)
                # deletes a variable that isn't there: that also tells the other programs to read the new PATH
                [Environment]::SetEnvironmentVariable('TAPEH_INSTALLER', $null, 'User')
                Write-Line '|4 Added that folder to the PATH of your user, and of this window.'
            }
        }
        finally { $key.Dispose() }
    }
    catch { Write-Line "|4 Couldn't change the PATH of your user. Add that folder to it yourself." }
    if (-not (Test-HasFolder $env:Path)) { $env:Path = "$($env:Path.TrimEnd(';'));$folder" }
    $first = Get-Command tapeh -CommandType Application -ErrorAction SilentlyContinue | Select-Object -First 1
    if ($first -and $first.Path -ne "$folder\tapeh.exe") {
        Write-Line '|  But another tapeh comes before it, and is the one that starts:'
        Write-Line "|  $($first.Path)"
    }

    Write-Line ''
    Write-Line "The programs aren't signed: Windows may ask before the first start."
    Write-Line ''
    Write-Line 'Next, go to the folder with your recordings and connect Claude Code:'
    Write-Line '  claude mcp add tapeh "--" tapeh mcp show.tapeh.json --auto-mode'
    Write-Line 'Or start a project yourself:'
    Write-Line '  tapeh init show.tapeh.json'
}

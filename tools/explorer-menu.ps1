<#
.SYNOPSIS
Adds Rubric to the right-click menu of Windows Explorer, for the current user.

.DESCRIPTION
Copies the release build to %LOCALAPPDATA%\Programs\Rubric (so that building
or cleaning the project does not break the menu) and adds:

- "Open with Rubric" for folders, drives and the empty space in a folder
- "Open with Rubric" for Markdown files, and Rubric in their "Open with" list

It needs no administrator rights and does not change which program opens
Markdown files by default; Windows lets only the user do that.
Run it again after a new build to update the copy.

.PARAMETER Remove
Removes the menu entries and the copied program.
#>
[CmdletBinding()]
param(
	[switch]$Remove,
	# The program to install. Default: the release build of this project.
	[string]$Exe,
	[string]$InstallDir = (Join-Path $env:LOCALAPPDATA 'Programs\Rubric'),
	# Another place to write to, for trying the script out.
	[string]$Classes = 'HKCU:\Software\Classes'
)
$ErrorActionPreference = 'Stop'
if (-not $Exe) {
	$Exe = Join-Path $PSScriptRoot '..\target\release\rubric.exe'
}

$extensions = '.md', '.markdown', '.mdx'
$progId = 'Rubric.Markdown'
$installed = Join-Path $InstallDir 'rubric.exe'
# Every key here belongs to Rubric alone, so removing one removes nothing else.
$folderKeys = 'Directory\shell\Rubric', 'Directory\Background\shell\Rubric', 'Drive\shell\Rubric'
$fileKeys = $extensions | ForEach-Object { "SystemFileAssociations\$_\shell\Rubric" }

function Set-DefaultValue([string]$Key, [string]$Value) {
	$path = Join-Path $Classes $Key
	if (-not (Test-Path -LiteralPath $path)) {
		New-Item -Path $path -Force | Out-Null
	}
	Set-Item -LiteralPath $path -Value $Value
}

function Add-Verb([string]$Key, [string]$Label, [string]$Command) {
	Set-DefaultValue $Key $Label
	Set-ItemProperty -LiteralPath (Join-Path $Classes $Key) -Name 'Icon' -Value "`"$installed`""
	Set-DefaultValue "$Key\command" $Command
}

function Update-Explorer {
	Add-Type -Namespace RubricMenu -Name Shell -MemberDefinition @'
[System.Runtime.InteropServices.DllImport("shell32.dll")]
public static extern void SHChangeNotify(int eventId, uint flags, System.IntPtr item1, System.IntPtr item2);
'@
	# SHCNE_ASSOCCHANGED: file associations changed.
	[RubricMenu.Shell]::SHChangeNotify(0x08000000, 0, [IntPtr]::Zero, [IntPtr]::Zero)
}

if (Test-Path -Path (Join-Path $InstallDir 'unins*.exe')) {
	throw "$InstallDir belongs to the installer, which adds the menu itself. Uninstall Rubric in Windows Settings first."
}

if ($Remove) {
	foreach ($key in @($folderKeys) + @($fileKeys) + $progId) {
		$path = Join-Path $Classes $key
		if (Test-Path -LiteralPath $path) {
			Remove-Item -LiteralPath $path -Recurse
		}
	}
	foreach ($extension in $extensions) {
		$path = Join-Path $Classes "$extension\OpenWithProgids"
		if (Test-Path -LiteralPath $path) {
			Remove-ItemProperty -LiteralPath $path -Name $progId -ErrorAction SilentlyContinue
		}
	}
	if (Test-Path -LiteralPath $installed) {
		Remove-Item -LiteralPath $installed
		if (-not (Get-ChildItem -LiteralPath $InstallDir -Force)) {
			Remove-Item -LiteralPath $InstallDir
		}
	}
	Update-Explorer
	Write-Host 'Rubric was removed from the right-click menu.'
	return
}

if (-not (Test-Path -LiteralPath $Exe)) {
	throw "$Exe does not exist. Run 'cargo build --release' first."
}
New-Item -ItemType Directory -Path $InstallDir -Force | Out-Null
try {
	Copy-Item -LiteralPath $Exe -Destination $installed -Force
} catch [System.IO.IOException] {
	throw "Cannot replace $installed. Close Rubric and run this again."
}

# The label follows the language of Windows. The letter is written as a code
# because Windows PowerShell reads files without a BOM in the ANSI code page.
$label = if ((Get-UICulture).TwoLetterISOLanguageName -eq 'tr') {
	"Rubric ile a$([char]0xE7)"
} else {
	'Open with Rubric'
}

# "\." because the path of a drive ends with a backslash, which would escape
# the closing quote.
foreach ($key in $folderKeys) {
	Add-Verb $key $label "`"$installed`" `"%V\.`""
}
foreach ($key in $fileKeys) {
	Add-Verb $key $label "`"$installed`" `"%1`""
}

Set-DefaultValue $progId 'Markdown'
Set-DefaultValue "$progId\DefaultIcon" "`"$installed`",0"
Set-DefaultValue "$progId\shell\open\command" "`"$installed`" `"%1`""
Set-ItemProperty -LiteralPath (Join-Path $Classes "$progId\shell\open") -Name 'FriendlyAppName' -Value 'Rubric'
foreach ($extension in $extensions) {
	$path = Join-Path $Classes "$extension\OpenWithProgids"
	if (-not (Test-Path -LiteralPath $path)) {
		New-Item -Path $path -Force | Out-Null
	}
	Set-ItemProperty -LiteralPath $path -Name $progId -Value ''
}
Update-Explorer
Write-Host "`"$label`" was added to the right-click menu. The program is $installed."
Write-Host 'On Windows 11 it is under "Show more options" (Shift+right-click opens that menu directly).'

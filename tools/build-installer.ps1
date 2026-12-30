#Requires -Version 7
<#
.SYNOPSIS
Builds the Windows installer into target\installer.

.DESCRIPTION
Builds the release program, collects the licenses of everything in it and
packs both with Inno Setup 6 (winget install JRSoftware.InnoSetup).
#>
[CmdletBinding()]
param(
	# Another name gives an installer for a separate, throwaway installation.
	[string]$AppName = 'Rubric'
)
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true
$root = Split-Path $PSScriptRoot
$target = 'x86_64-pc-windows-msvc'

$iscc = @(
	(Get-Command iscc -ErrorAction SilentlyContinue).Source
	"$env:LOCALAPPDATA\Programs\Inno Setup 6\ISCC.exe"
	"${env:ProgramFiles(x86)}\Inno Setup 6\ISCC.exe"
) | Where-Object { $_ -and (Test-Path -LiteralPath $_) } | Select-Object -First 1
if (-not $iscc) {
	throw 'Inno Setup 6 is missing. Install it with: winget install JRSoftware.InnoSetup'
}

function Write-Licenses([string]$Path) {
	$used = cargo tree --locked -p rubric-app -e normal --target $target --prefix none -f '{p}' |
		ForEach-Object { ($_ -split ' ')[0..1] -join ' ' } | Sort-Object -Unique
	$packages = (cargo metadata --locked --format-version 1 --filter-platform $target | ConvertFrom-Json).packages |
		Where-Object { $_.source -and "$($_.name) v$($_.version)" -in $used } | Sort-Object name, version
	# Not -match: with Turkish settings its "i" does not match the I of LICENSE.
	$names = [regex]::new('^(licen[cs]e|copying|notice|unlicense)', 'IgnoreCase, CultureInvariant')
	$texts = [Collections.Generic.Dictionary[string, Collections.Generic.List[string]]]::new([StringComparer]::Ordinal)
	$list = foreach ($package in $packages) {
		$files = Get-ChildItem -LiteralPath (Split-Path $package.manifest_path) -File |
			Where-Object { $names.IsMatch($_.Name) }
		foreach ($file in $files) {
			$text = (Get-Content -LiteralPath $file.FullName -Raw).Trim() -replace "`r`n", "`n"
			if (-not $texts.ContainsKey($text)) { $texts[$text] = [Collections.Generic.List[string]]::new() }
			$texts[$text].Add("$($package.name) $($package.version)")
		}
		$note = $files ? '' : " (no license file in the package; by $($package.authors -join ', '))"
		"$($package.name) $($package.version): $($package.license). $($package.repository)$note"
	}
	$line = '=' * 78
	$mit = @'
Permission is hereby granted, free of charge, to any person obtaining a copy
of this software and associated documentation files (the "Software"), to deal
in the Software without restriction, including without limitation the rights
to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
copies of the Software, and to permit persons to whom the Software is
furnished to do so, subject to the following conditions:

The above copyright notice and this permission notice shall be included in all
copies or substantial portions of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE
SOFTWARE.
'@
	$parts = @(
		'Rubric contains the packages below, each under its own license.'
		'Where a package offers a choice that includes Apache-2.0, that is the one'
		'used; its text is in LICENSE.txt. The source of each package is at its'
		'address and on https://crates.io.'
		''
		$list
		''
		$line
		'The packages above without a license file that name the MIT license use this'
		'text, with the copyright of the authors listed there:'
		$line
		''
		$mit
		foreach ($text in $texts.Keys) { ''; $line; $texts[$text] -join ', '; $line; ''; $text }
	)
	Set-Content -LiteralPath $Path -Value $parts -Encoding utf8
	if ($texts.Count -lt 50) { throw "Only $($texts.Count) license texts were found." }
	"$(@($list).Count) packages, $($texts.Count) license texts"
}

Push-Location $root
try {
	# The program keeps source paths for its panic messages. Shorten them, or
	# they show the name of the user who built it.
	$cargoHome = $env:CARGO_HOME ? $env:CARGO_HOME : (Join-Path $HOME '.cargo')
	$remap = "'--remap-path-prefix=$cargoHome=cargo', '--remap-path-prefix=$root=rubric'"
	# The same for the C code in some crates.
	$env:CFLAGS_x86_64_pc_windows_msvc = "/d1trimfile:$cargoHome\"
	cargo build --release --locked --config "target.$target.rustflags=[$remap]"
	$program = [IO.File]::ReadAllText("$root\target\release\rubric.exe", [Text.Encoding]::Latin1)
	$user = Split-Path $HOME -Leaf
	$wide = $user.ToCharArray() -join "`0"
	if ($program.Contains("\$user\", 'OrdinalIgnoreCase') -or $program.Contains($wide, 'OrdinalIgnoreCase')) {
		Write-Warning "The program still contains paths in $HOME."
	}
	New-Item -ItemType Directory -Path target\installer -Force | Out-Null
	Write-Licenses 'target\installer\THIRD-PARTY-LICENSES.txt'
	& $iscc /Qp "/DAppName=$AppName" installer\rubric.iss
	Get-ChildItem target\installer -Filter *-setup.exe | ForEach-Object {
		$hash = (Get-FileHash -LiteralPath $_.FullName -Algorithm SHA256).Hash.ToLower()
		"{0}  {1:N1} MB  sha256 {2}" -f $_.Name, ($_.Length / 1MB), $hash
	}
} finally {
	Pop-Location
}

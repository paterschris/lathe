$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true

$CARGO_ABOUT_VERSION="0.8.2"
$outputFile=$args[0] ? $args[0] : "$(Get-Location)/assets/licenses.md"
$templateFile="script/licenses/template.md.hbs"

New-Item -Path "$outputFile" -ItemType File -Value "" -Force

@(
    "# ###### THEME LICENSES ######`n"
    Get-Content assets/themes/LICENSES
    "`n# ###### ICON LICENSES ######`n"
    Get-Content assets/icons/LICENSES
    "`n# ###### SCINTILLA LICENSE ######`n"
    "The change history in crates/change_history is ported from Scintilla.`n"
    Get-Content crates/change_history/LICENSE-SCINTILLA
    "`n# ###### CODE LICENSES ######`n"
) | Add-Content -Path $outputFile

$needsInstall = $false
try {
    $versionOutput = cargo about --version
    if (-not ($versionOutput -match "cargo-about $CARGO_ABOUT_VERSION")) {
        $needsInstall = $true
    } else {
        Write-Output "cargo-about@$CARGO_ABOUT_VERSION is already installed"
    }
} catch {
    $needsInstall = $true
}

if ($needsInstall) {
    Write-Output "Installing cargo-about@$CARGO_ABOUT_VERSION..."
    cargo install "cargo-about@$CARGO_ABOUT_VERSION"
}

Write-Output "Generating cargo licenses"

$failFlag = $env:ALLOW_MISSING_LICENSES ? "" : "--fail"
# `cargo about -o` replaces the file it writes, so it writes to a temporary file that is
# appended after the theme, icon and Scintilla licenses.
$codeLicensesFile = New-TemporaryFile
try {
    $cargoArgs = @('about', 'generate', $failFlag, '-c', 'script/licenses/zed-licenses.toml', $templateFile, '-o', $codeLicensesFile.FullName) | Where-Object { $_ }
    cargo @cargoArgs
    Get-Content $codeLicensesFile -Encoding utf8 | Add-Content -Path $outputFile
} finally {
    Remove-Item $codeLicensesFile
}

Write-Output "Applying replacements"
$replacements = @{
    '&quot;' = '"'
    '&#x27;' = "'"
    '&#x3D;' = '='
    '&#x60;' = '`'
    '&lt;'   = '<'
    '&gt;'   = '>'
}
$content = Get-Content $outputFile
foreach ($find in $replacements.keys) {
    $content = $content -replace $find, $replacements[$find]
}
$content | Set-Content $outputFile

Write-Output "generate-licenses completed. See $outputFile"

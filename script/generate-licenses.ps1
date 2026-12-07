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
    "`n# ###### CODE LICENSES ######`n"
) | Add-Content -Path $outputFile

$needsInstall = $false
try {
    $versionOutput = cargo about --version
    if (-not ($versionOutput -match "cargo-about $CARGO_ABOUT_VERSION")) {
        $needsInstall = $true
    } else {
        Write-Host "cargo-about@$CARGO_ABOUT_VERSION is already installed"
    }
} catch {
    $needsInstall = $true
}

if ($needsInstall) {
    Write-Host "Installing cargo-about@$CARGO_ABOUT_VERSION..."
    cargo install "cargo-about@$CARGO_ABOUT_VERSION"
}

Write-Host "Generating cargo licenses"

$failFlag = $env:ALLOW_MISSING_LICENSES ? "" : "--fail"
# `cargo about -o` replaces the file it writes, so it writes to a temporary file that is
# appended after the theme and icon licenses.
$codeLicensesFile = New-TemporaryFile
try {
    $args = @('about', 'generate', $failFlag, '-c', 'script/licenses/zed-licenses.toml', $templateFile, '-o', $codeLicensesFile.FullName) | Where-Object { $_ }
    cargo @args
    Get-Content $codeLicensesFile -Encoding utf8 | Add-Content -Path $outputFile
} finally {
    Remove-Item $codeLicensesFile
}

Write-Host "Applying replacements"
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

# `cargo about -o` rewrites the whole file, so the Scintilla notice is appended afterwards.
@(
    "`n# ###### SCINTILLA LICENSE ######`n"
    "The change history in crates/change_history is ported from Scintilla.`n"
    Get-Content crates/change_history/LICENSE-SCINTILLA
) | Add-Content -Path $outputFile

Write-Host "generate-licenses completed. See $outputFile"

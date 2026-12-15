#Requires -Version 5.1
$ErrorActionPreference = "Stop"

$SCCACHE_VERSION = "v0.16.0"
$SCCACHE_DIR = "./target/sccache"

function Install-Sccache {
    New-Item -ItemType Directory -Path $SCCACHE_DIR -Force | Out-Null

    $sccachePath = Join-Path $SCCACHE_DIR "sccache.exe"
    $expectedVersion = "sccache $($SCCACHE_VERSION.Substring(1))"
    $installedVersion = $null
    if (Test-Path $sccachePath) {
        try {
            $installedVersion = & $sccachePath --version
        }
        catch {
            Write-Output "Cached sccache binary is invalid; reinstalling"
            $installedVersion = $null
        }
    }

    if ($installedVersion -eq $expectedVersion) {
        Write-Output "sccache already cached: $installedVersion"
    }
    else {
        if ($installedVersion) {
            Write-Output "Stopping cached $installedVersion server before upgrading..."
            try {
                & $sccachePath --stop-server *> $null
                if ($LASTEXITCODE -ne 0) {
                    Write-Output "No running sccache server to stop"
                }
            }
            catch {
                Write-Output "No running sccache server to stop"
            }
        }

        Write-Output "Installing sccache ${SCCACHE_VERSION} from GitHub releases..."

        $arch = if ([Environment]::Is64BitOperatingSystem) { "x86_64" } else { "i686" }
        $archive = "sccache-${SCCACHE_VERSION}-${arch}-pc-windows-msvc.zip"
        $basename = "sccache-${SCCACHE_VERSION}-${arch}-pc-windows-msvc"
        $url = "https://github.com/mozilla/sccache/releases/download/${SCCACHE_VERSION}/${archive}"

        $tempDir = Join-Path $env:TEMP "sccache-install"
        New-Item -ItemType Directory -Path $tempDir -Force | Out-Null

        try {
            $archivePath = Join-Path $tempDir $archive
            Invoke-WebRequest -Uri $url -OutFile $archivePath
            Expand-Archive -Path $archivePath -DestinationPath $tempDir

            $extractedPath = Join-Path $tempDir $basename "sccache.exe"
            Move-Item -Path $extractedPath -Destination $sccachePath -Force

            Write-Output "Installed sccache: $(& $sccachePath --version)"
        }
        finally {
            Remove-Item -Recurse -Force $tempDir -ErrorAction SilentlyContinue
        }
    }

    $absolutePath = (Resolve-Path $SCCACHE_DIR).Path
    if ($env:GITHUB_PATH) {
        $absolutePath | Out-File -FilePath $env:GITHUB_PATH -Append -Encoding utf8
    }
    $env:PATH = "$absolutePath;$env:PATH"

    # Verify sccache is available in PATH - fail fast if not
    $sccacheCmd = Get-Command sccache -ErrorAction SilentlyContinue
    if (-not $sccacheCmd) {
        Write-Output "::error::sccache was installed but is not found in PATH"
        Write-Output "PATH: $env:PATH"
        Write-Output "Expected location: $absolutePath"
        if (Test-Path (Join-Path $absolutePath "sccache.exe")) {
            Write-Output "sccache.exe exists at expected location but is not in PATH"
            Write-Output "Directory contents:"
            Get-ChildItem $absolutePath | ForEach-Object { Write-Output "  $_" }
        } else {
            Write-Output "sccache.exe NOT found at expected location"
        }
        exit 1
    }
}

function Configure-Sccache {
    if (-not $env:R2_ACCOUNT_ID) {
        Write-Output "R2_ACCOUNT_ID not set, skipping sccache configuration"
        return
    }

    # Verify sccache is available before configuring
    $sccacheCmd = Get-Command sccache -ErrorAction SilentlyContinue
    if (-not $sccacheCmd) {
        Write-Output "::error::sccache not found in PATH, cannot configure RUSTC_WRAPPER"
        Write-Output "PATH: $env:PATH"
        exit 1
    }

    Write-Output "Configuring sccache with Cloudflare R2..."

    $bucket = if ($env:SCCACHE_BUCKET) { $env:SCCACHE_BUCKET } else { "sccache-zed" }
    $keyPrefix = if ($env:SCCACHE_KEY_PREFIX) { $env:SCCACHE_KEY_PREFIX } else { "sccache/" }
    $baseDir = if ($env:GITHUB_WORKSPACE) { $env:GITHUB_WORKSPACE } else { (Get-Location).Path }

    # Use the absolute path to sccache binary for RUSTC_WRAPPER to avoid
    # any PATH race conditions between GITHUB_PATH and GITHUB_ENV
    $sccacheBin = (Get-Command sccache).Source

    # Set in current process
    $env:SCCACHE_ENDPOINT = "https://$($env:R2_ACCOUNT_ID).r2.cloudflarestorage.com"
    $env:SCCACHE_BUCKET = $bucket
    $env:SCCACHE_REGION = "auto"
    $env:SCCACHE_S3_KEY_PREFIX = $keyPrefix
    $env:SCCACHE_BASEDIRS = $baseDir
    $env:AWS_ACCESS_KEY_ID = $env:R2_ACCESS_KEY_ID
    $env:AWS_SECRET_ACCESS_KEY = $env:R2_SECRET_ACCESS_KEY
    $env:RUSTC_WRAPPER = $sccacheBin

    # Also write to GITHUB_ENV for subsequent steps
    if ($env:GITHUB_ENV) {
        @(
            "SCCACHE_ENDPOINT=$($env:SCCACHE_ENDPOINT)"
            "SCCACHE_BUCKET=$($env:SCCACHE_BUCKET)"
            "SCCACHE_REGION=$($env:SCCACHE_REGION)"
            "SCCACHE_S3_KEY_PREFIX=$($env:SCCACHE_S3_KEY_PREFIX)"
            "SCCACHE_BASEDIRS=$($env:SCCACHE_BASEDIRS)"
            "AWS_ACCESS_KEY_ID=$($env:AWS_ACCESS_KEY_ID)"
            "AWS_SECRET_ACCESS_KEY=$($env:AWS_SECRET_ACCESS_KEY)"
            "RUSTC_WRAPPER=$($env:RUSTC_WRAPPER)"
        ) | Out-File -FilePath $env:GITHUB_ENV -Append -Encoding utf8
    }

    Write-Output "✓ sccache configured with Cloudflare R2 (bucket: $bucket)"
}

function Show-Config {
    Write-Output "=== sccache configuration ==="
    Write-Output "sccache version: $(sccache --version)"
    Write-Output "sccache path: $((Get-Command sccache).Source)"
    Write-Output "RUSTC_WRAPPER: $($env:RUSTC_WRAPPER ?? '<not set>')"
    Write-Output "SCCACHE_BUCKET: $($env:SCCACHE_BUCKET ?? '<not set>')"
    Write-Output "SCCACHE_ENDPOINT: $($env:SCCACHE_ENDPOINT ?? '<not set>')"
    Write-Output "SCCACHE_REGION: $($env:SCCACHE_REGION ?? '<not set>')"
    Write-Output "SCCACHE_S3_KEY_PREFIX: $($env:SCCACHE_S3_KEY_PREFIX ?? '<not set>')"
    Write-Output "SCCACHE_BASEDIRS: $($env:SCCACHE_BASEDIRS ?? '<not set>')"

    if ($env:AWS_ACCESS_KEY_ID) {
        Write-Output "AWS_ACCESS_KEY_ID: <set>"
    }
    else {
        Write-Output "AWS_ACCESS_KEY_ID: <not set>"
    }

    if ($env:AWS_SECRET_ACCESS_KEY) {
        Write-Output "AWS_SECRET_ACCESS_KEY: <set>"
    }
    else {
        Write-Output "AWS_SECRET_ACCESS_KEY: <not set>"
    }

    Write-Output "=== sccache stats ==="
    sccache --show-stats
}

Install-Sccache
Configure-Sccache
Show-Config

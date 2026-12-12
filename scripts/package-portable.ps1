<#
.SYNOPSIS
    Builds the Pinara Windows x64 portable ZIP and optionally the per-user NSIS installer.

.DESCRIPTION
    Runs `cargo build --release --locked -p pinara` on Windows x64 MSVC, verifies
    the produced binary is a Windows x64 PE executable (0x8664), and writes a
    portable ZIP plus sidecar `.zip.sha256` into a dedicated non-clobbering
    version/commit output directory.

    Package contents (fixed manifest; no third-party SDKs or toolchains bundled):
      - pinara.exe
      - LICENSE
      - THIRD_PARTY_NOTICES.md, licenses/ and source/
      - PORTABLE_NOTES.md
      - VERSION.json
      - SHA256SUMS.txt

.EXAMPLE
    pwsh -NoProfile -File scripts/package-portable.ps1 -TargetDir E:/code/Pinara/target -Verify
#>
[CmdletBinding()]
param(
    [string]$OutputDir,
    [string]$TargetDir,
    [switch]$WithInstaller,
    [switch]$Verify
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

$script:Utf8NoBom = [System.Text.UTF8Encoding]::new($false)
$script:ExpectedTarget = 'x86_64-pc-windows-msvc'
$script:CanonicalBuildCommand = 'cargo build --release --locked -p pinara'
. "$PSScriptRoot/portable-notices.ps1"
. "$PSScriptRoot/installer.ps1"

function Write-Utf8File {
    param([Parameter(Mandatory)][string]$Path, [Parameter(Mandatory)][string]$Content)
    [System.IO.File]::WriteAllText($Path, $Content, $script:Utf8NoBom)
}

function Get-Sha256Hex {
    param([Parameter(Mandatory)][string]$Path)
    return (Get-FileHash -LiteralPath $Path -Algorithm SHA256).Hash.ToLowerInvariant()
}

function Assert-Win64PeBinary {
    param([Parameter(Mandatory)][string]$Path)
    if (-not (Test-Path -LiteralPath $Path -PathType Leaf)) {
        throw "Release binary not found: $Path"
    }
    $fs = [System.IO.File]::OpenRead($Path)
    try {
        if ($fs.Length -lt 64) { throw "Binary too small to be a PE executable: $Path" }
        $reader = [System.IO.BinaryReader]::new($fs)
        if ($reader.ReadUInt16() -ne 0x5A4D) { throw "Missing MZ header: $Path" }
        $fs.Position = 0x3C
        $peOffset = $reader.ReadInt32()
        if ($peOffset -lt 0 -or ($peOffset + 6) -gt $fs.Length) {
            throw "Invalid PE header offset ($peOffset): $Path"
        }
        $fs.Position = $peOffset
        if ($reader.ReadUInt32() -ne 0x00004550) { throw "Missing PE signature: $Path" }
        $machine = $reader.ReadUInt16()
        if ($machine -ne 0x8664) {
            throw ("Expected Windows x64 (0x8664) PE binary, got 0x{0:X4}: {1}" -f $machine, $Path)
        }
        # PE signature + COFF header + Subsystem offset in the optional header.
        $fs.Position = $peOffset + 4 + 20 + 68
        if ($reader.ReadUInt16() -ne 2) { throw "Expected Windows GUI subsystem: $Path" }
    }
    finally {
        $fs.Dispose()
    }
}

function Get-HostTargetInfo {
    $rustcVerbose = & rustc -vV
    if ($LASTEXITCODE -ne 0) { throw "Failed to query rustc -vV" }
    $hostLine = $rustcVerbose | Where-Object { $_ -like 'host:*' } | Select-Object -First 1
    $hostTriple = if ($hostLine) { $hostLine.Substring(5).Trim() } else { '' }
    if ($hostTriple -ne $script:ExpectedTarget) {
        throw "Expected rustc host '$($script:ExpectedTarget)', got '$hostTriple'"
    }
    $cargoVersion = (& cargo --version | Select-Object -First 1).Trim()
    return [pscustomobject]@{
        HostTriple   = $hostTriple
        RustcVersion = ($rustcVerbose | Select-Object -First 1).Trim()
        CargoVersion = $cargoVersion
    }
}

function Test-PinaraPortableArchive {
    param(
        [Parameter(Mandatory)][string]$ZipPath,
        [Parameter(Mandatory)][string]$ZipSha256Path,
        [Parameter(Mandatory)][string]$ExpectedRootName
    )
    $sidecar = Get-Content -LiteralPath $ZipSha256Path -Encoding UTF8 |
        Where-Object { $_.Trim().Length -gt 0 } | Select-Object -First 1
    if (-not ($sidecar -match '^([0-9a-f]{64})\s+\*(.+)$')) {
        throw "Invalid sidecar SHA-256 format: $ZipSha256Path"
    }
    if ($Matches[2].Trim() -ne (Split-Path -Path $ZipPath -Leaf)) {
        throw "Sidecar filename mismatch in $ZipSha256Path"
    }
    if ((Get-Sha256Hex -Path $ZipPath) -ne $Matches[1]) {
        throw "ZIP SHA-256 mismatch for $ZipPath"
    }

    $verifyTemp = Join-Path ([System.IO.Path]::GetTempPath()) ("Pinara Portable Verify " + [Guid]::NewGuid().ToString('N'))
    $spacedDir = Join-Path $verifyTemp 'Extract Path With Spaces'
    New-Item -ItemType Directory -Path $spacedDir -Force | Out-Null
    try {
        Expand-Archive -LiteralPath $ZipPath -DestinationPath $spacedDir -Force
        $root = Join-Path $spacedDir $ExpectedRootName
        foreach ($name in @('pinara.exe', 'LICENSE', 'PORTABLE_NOTES.md', 'VERSION.json', 'SHA256SUMS.txt',
            'THIRD_PARTY_NOTICES.md', 'licenses/crates.txt', 'licenses/Apache-2.0.txt', 'licenses/supplemental.txt',
            'licenses/LICENSE-LUCIDE', 'licenses/libusb-COPYING', 'licenses/rust/COPYRIGHT-library.html',
            'source/libusb1-sys-0.7.0.crate', 'source/option-ext-0.2.0.crate')) {
            $item = Join-Path $root $name
            if (!(Test-Path -LiteralPath $item -PathType Leaf) -or !(Get-Item -LiteralPath $item).Length) {
                throw "Missing required package file after extraction: $name"
            }
        }
        Assert-Win64PeBinary -Path (Join-Path $root 'pinara.exe')

        $ver = Get-Content -LiteralPath (Join-Path $root 'VERSION.json') -Raw -Encoding UTF8 | ConvertFrom-Json
        if ($ver.target -ne $script:ExpectedTarget -or -not $ver.version -or -not $ver.license) {
            throw "VERSION.json missing required fields or unexpected target"
        }
        $notices = Get-Content "$root/THIRD_PARTY_NOTICES.md" -Raw -Encoding utf8
        if ($ver.source_commit -notmatch '^[0-9a-f]{40}$' -or !$notices.Contains($ver.source_commit)) {
            throw 'Missing corresponding source revision'
        }
        if (!$ver.git_dirty) {
            $src = [IO.Compression.ZipFile]::OpenRead("$root/source/pinara-$($ver.source_commit).zip")
            try {
                foreach ($path in 'Cargo.lock','Cargo.toml','scripts/package-portable.ps1','scripts/portable-notices.ps1','apps/pinara/src/main.rs') {
                    if (!$src.GetEntry($path)) { throw "Missing source entry: $path" }
                }
            } finally { $src.Dispose() }
        } elseif (!$notices.Contains('Do not redistribute')) { throw 'Dirty build must be labeled' }

        $notesText = Get-Content -LiteralPath (Join-Path $root 'PORTABLE_NOTES.md') -Raw -Encoding UTF8
        if ($notesText -match '[\x00-\x08\x0B\x0C\x0E-\x1F]') {
            throw "Unexpected control character detected in PORTABLE_NOTES.md"
        }
        if ($notesText -match '\{\{[A-Z0-9_]+\}\}' -or $notesText.Contains('$commitTag')) {
            throw "Unreplaced template placeholder detected in PORTABLE_NOTES.md"
        }
        $expectedCommitTag = if ($ver.git_dirty) { "$($ver.git_commit)-dirty" } else { [string]$ver.git_commit }
        if (-not $notesText.Contains("``$expectedCommitTag``")) {
            throw "PORTABLE_NOTES.md missing expected commit tag '$expectedCommitTag'"
        }
        if (-not $notesText.Contains('`arm-none-eabi-gcc`') -or -not $notesText.Contains('`clangd`')) {
            throw "PORTABLE_NOTES.md missing expected literal Markdown tool spans"
        }

        $sumsPath = Join-Path $root 'SHA256SUMS.txt'
        $recorded = @{}
        foreach ($line in (Get-Content -LiteralPath $sumsPath -Encoding UTF8 | Where-Object { $_.Trim().Length -gt 0 })) {
            if (-not ($line -match '^([0-9a-f]{64})\s+\*(.+)$')) {
                throw "Malformed SHA256SUMS.txt line: $line"
            }
            $recorded[$Matches[2].Trim()] = $Matches[1]
        }

        $actualFiles = @(Get-ChildItem -LiteralPath $root -Recurse -File | Where-Object { $_.FullName -ne $sumsPath })
        if ($actualFiles.Count -ne $recorded.Count) {
            throw "SHA256SUMS.txt entry count mismatch ($($recorded.Count) vs $($actualFiles.Count))"
        }
        foreach ($file in $actualFiles) {
            $rel = $file.FullName.Substring($root.Length).TrimStart('\', '/').Replace('\', '/')
            if (-not $recorded.ContainsKey($rel)) { throw "Unlisted file in archive: $rel" }
            if ((Get-Sha256Hex -Path $file.FullName) -ne $recorded[$rel]) {
                throw "SHA-256 mismatch for '$rel'"
            }
        }
    }
    finally {
        if (Test-Path -LiteralPath $verifyTemp) {
            Remove-Item -LiteralPath $verifyTemp -Recurse -Force
        }
    }
}

function New-PinaraPortablePackage {
    param(
        [Parameter(Mandatory)][string]$RepoRoot,
        [Parameter(Mandatory)][string]$ReleaseBinaryPath,
        [Parameter(Mandatory)][string]$OutputDir,
        [switch]$WithInstaller,
        [switch]$Verify
    )
    $hostInfo = Get-HostTargetInfo
    Assert-Win64PeBinary -Path $ReleaseBinaryPath

    $licensePath = Join-Path $RepoRoot 'LICENSE'
    if (-not (Test-Path -LiteralPath $licensePath -PathType Leaf)) {
        throw "Repository LICENSE not found: $licensePath"
    }

    Push-Location -LiteralPath $RepoRoot
    try {
        $meta = & cargo metadata --locked --format-version 1 --filter-platform $script:ExpectedTarget | ConvertFrom-Json
        if ($LASTEXITCODE -ne 0) { throw "cargo metadata --locked failed" }
    }
    finally {
        Pop-Location
    }

    $pinaraPkg = $meta.packages | Where-Object { $_.name -eq 'pinara' } | Select-Object -First 1
    if (-not $pinaraPkg) { throw "Package 'pinara' not found in cargo metadata" }

    $wsIds = [System.Collections.Generic.HashSet[string]]::new([string[]]$meta.workspace_members)
    $directIds = [System.Collections.Generic.HashSet[string]]::new()
    foreach ($node in $meta.resolve.nodes) {
        if ($wsIds.Contains($node.id)) {
            foreach ($dep in $node.dependencies) { [void]$directIds.Add($dep) }
        }
    }
    $lockedDeps = [ordered]@{}
    $meta.packages |
        Where-Object { $directIds.Contains($_.id) -and -not $wsIds.Contains($_.id) } |
        Sort-Object name |
        ForEach-Object { $lockedDeps[$_.name] = $_.version }

    $revision = (& git -C $RepoRoot rev-parse HEAD).Trim()
    if ($LASTEXITCODE -ne 0 -or $revision -notmatch '^[0-9a-f]{40}$') { throw "Failed to resolve git commit" }
    $gitCommit = $revision.Substring(0, 12)
    $gitDirty = [bool](& git -C $RepoRoot status --short)
    if ($LASTEXITCODE -or ($env:GITHUB_ACTIONS -and ($gitDirty -or $revision -ne $env:GITHUB_SHA))) {
        throw 'Cannot establish a matching clean CI checkout'
    }
    $commitTag = if ($gitDirty) { "$gitCommit-dirty" } else { $gitCommit }
    $packageName = "pinara-$($pinaraPkg.version)-$commitTag-windows-x64-portable"
    $utcNow = [DateTime]::UtcNow.ToString('yyyy-MM-ddTHH:mm:ssZ')
    $utcStamp = [DateTime]::UtcNow.ToString('yyyyMMddTHHmmssfffZ')

    New-Item -ItemType Directory -Path $OutputDir -Force | Out-Null
    $resolvedOut = (Resolve-Path -LiteralPath $OutputDir).Path
    $stageDir = Join-Path $resolvedOut (".pinara-stage-" + [Guid]::NewGuid().ToString('N'))
    $stageRoot = Join-Path $stageDir $packageName
    New-Item -ItemType Directory -Path $stageRoot -Force | Out-Null

    try {
        Copy-Item -LiteralPath $ReleaseBinaryPath -Destination (Join-Path $stageRoot 'pinara.exe') -Force
        Copy-Item -LiteralPath $licensePath -Destination (Join-Path $stageRoot 'LICENSE') -Force
        Push-Location -LiteralPath $RepoRoot
        try { Write-PinaraNotices $meta $stageRoot $revision $gitDirty }
        finally { Pop-Location }

        $versionObj = [ordered]@{
            schema_version      = 1
            package_name        = $packageName
            version             = $pinaraPkg.version
            license             = $pinaraPkg.license
            target              = $hostInfo.HostTriple
            git_commit          = $gitCommit
            source_commit       = $revision
            git_dirty           = $gitDirty
            build_command       = $script:CanonicalBuildCommand
            rustc_version       = $hostInfo.RustcVersion
            cargo_version       = $hostInfo.CargoVersion
            packaged_utc        = $utcNow
            locked_dependencies = $lockedDeps
        }
        Write-Utf8File -Path (Join-Path $stageRoot 'VERSION.json') -Content (($versionObj | ConvertTo-Json -Depth 4) + "`n")

        $notesTemplate = @'
# Pinara Windows x64 发行说明

- **版本**：{{VERSION}}（commit `{{COMMIT_TAG}}`）
- **目标平台**：{{TARGET}}
- **许可证**：{{LICENSE}}（全文见同目录 `LICENSE`）
- **打包时间 (UTC)**：{{PACKAGED_UTC}}
- **构建与锁定依赖**：见同目录 `VERSION.json`
- 第三方声明及对应源码见 `THIRD_PARTY_NOTICES.md`、`licenses/` 和 `source/`。带 `-dirty` 标记的本地构建仅供测试，不可作为发行包。

## 1. 快速开始

1. 安装版从开始菜单启动。便携版解压到本地目录后运行 `pinara.exe`。
2. 首次启动会自动检测本机外部工具，也可在设置页手动指定路径。
3. 用户配置与状态写入平台标准目录（`%APPDATA%\Pinara` 与 `%LOCALAPPDATA%\Pinara`），不污染解压目录；工程配置保存在工程内 `.pinara/project.toml`（本机覆盖为 `.pinara/local.toml`）。

## 2. 支持矩阵

| 类别 | 当前范围 | 说明 |
| --- | --- | --- |
| 宿主环境 | Windows 11 x64 (`x86_64-pc-windows-msvc`) | 需本机可用 GPU 图形驱动供 GPUI 渲染 |
| 工程与构建 | CMake + Ninja + CMake File API | 编译事实以 CMake 与 `compile_commands.json` 为准 |
| 目标硬件基线 | STM32F103 Medium-density (Cortex-M3) + ST-LINK/V2 (SWD) | 通过外部 OpenOCD 烧录校验、Arm GDB MI3 源码调试 |
| 串口监视器 | Windows 原生 COM 枚举与收发 | 启动时不自动连接；需连接物理串口设备实测 |

## 3. 外部工具说明

发行包不捆绑第三方 SDK 或外部工具链。完整构建、烧录、调试与语言服务需自行从官方渠道安装以下工具，各外部工具的授权由其各自发布方与许可条款决定：

- **CMake**（必需）：工程配置与构建驱动
- **Ninja**（推荐）：CMake 构建后端
- **Arm GNU Toolchain**（`arm-none-eabi-gcc`、`arm-none-eabi-gdb`，构建/调试必需）
- **OpenOCD**（烧录/调试必需，支持 ST-LINK SWD）
- **`clangd`**（可选）：C/C++ 补全、悬停、跳转与诊断

## 4. 已知限制

- UNC 共享路径、网络映射盘与超长路径尚未纳入已验证矩阵。
- 外部工具闭环与真机串口链路以对应版本验证记录为准。
- 在“设置 → 关于”检查更新或切换自动更新（安装版默认开启，便携版默认关闭）。更新使用系统 curl 和 Windows PowerShell，需要完整的发行包和可写的程序目录。更新后重启生效，旧版位于程序目录的 `.pinara-backup-<版本>` 中。
- 不包含签名安装器或外部工具包托管。

## 5. 校验值核对

在解压后的目录内运行：

~~~powershell
Get-Content -LiteralPath '.\SHA256SUMS.txt' | ForEach-Object {
    if ($_ -match '^([0-9a-f]{64})\s+\*(.+)$') {
        $actual = (Get-FileHash -LiteralPath ($Matches[2] -replace '/', '\') -Algorithm SHA256).Hash.ToLowerInvariant()
        if ($actual -ne $Matches[1]) { throw "SHA-256 mismatch: $($Matches[2])" }
    }
}
Write-Host "All SHA-256 checksums verified."
~~~
'@
        $notes = $notesTemplate.
            Replace('{{VERSION}}', [string]$pinaraPkg.version).
            Replace('{{COMMIT_TAG}}', $commitTag).
            Replace('{{TARGET}}', [string]$hostInfo.HostTriple).
            Replace('{{LICENSE}}', [string]$pinaraPkg.license).
            Replace('{{PACKAGED_UTC}}', $utcNow)
        Write-Utf8File -Path (Join-Path $stageRoot 'PORTABLE_NOTES.md') -Content ($notes + "`n")

        $sumLines = @(
            Get-ChildItem -LiteralPath $stageRoot -Recurse -File |
                Sort-Object { $_.FullName.Substring($stageRoot.Length).TrimStart('\', '/').Replace('\', '/') } |
                ForEach-Object {
                    $rel = $_.FullName.Substring($stageRoot.Length).TrimStart('\', '/').Replace('\', '/')
                    "$(Get-Sha256Hex -Path $_.FullName) *$rel"
                }
        )
        Write-Utf8File -Path (Join-Path $stageRoot 'SHA256SUMS.txt') -Content (($sumLines -join "`n") + "`n")

        # Build ZIP and sidecar inside staging first so failures never touch existing outputs.
        $publishDir = Join-Path $stageDir 'publish'
        [void][IO.Directory]::CreateDirectory($publishDir)
        $tempZip = Join-Path $publishDir "$packageName.zip"
        $tempSha = "$tempZip.sha256"
        Compress-Archive -LiteralPath $stageRoot -DestinationPath $tempZip -CompressionLevel Optimal
        $zipHash = Get-Sha256Hex -Path $tempZip
        Write-Utf8File -Path $tempSha -Content "$zipHash *$packageName.zip`n"

        if ($Verify) {
            Test-PinaraPortableArchive -ZipPath $tempZip -ZipSha256Path $tempSha -ExpectedRootName $packageName
        }

        if ($WithInstaller) {
            $setupName = ($packageName -replace '-portable$', '-setup.exe')
            New-PinaraInstaller $stageRoot $pinaraPkg.version (Join-Path $publishDir $setupName)
        }

        # Publish all artifacts and checksums together on the output volume.
        $runDir = Join-Path $resolvedOut $packageName
        if (Test-Path -LiteralPath $runDir) {
            $runDir = Join-Path $resolvedOut "$packageName-$utcStamp"
        }
        [IO.Directory]::Move($publishDir, $runDir)

        $finalZip = Join-Path $runDir "$packageName.zip"
        $finalSha = "$finalZip.sha256"

        [pscustomobject]@{
            PackageName   = $packageName
            Version       = $pinaraPkg.version
            License       = $pinaraPkg.license
            Target        = $hostInfo.HostTriple
            Commit        = $commitTag
            ZipPath       = $finalZip
            ZipSha256Path = $finalSha
            ZipSha256     = $zipHash
            Verified      = [bool]$Verify
        }
    }
    finally {
        if (Test-Path -LiteralPath $stageDir) {
            Remove-Item -LiteralPath $stageDir -Recurse -Force
        }
    }
}

if ($MyInvocation.InvocationName -ne '.') {
    $repoRoot = (Resolve-Path -LiteralPath (Join-Path $PSScriptRoot '..')).Path
    $resolvedTargetDir = if ($TargetDir) {
        $TargetDir
    }
    elseif ($env:CARGO_TARGET_DIR) {
        $env:CARGO_TARGET_DIR
    }
    else {
        Join-Path $repoRoot 'target'
    }
    $resolvedTargetDir = $ExecutionContext.SessionState.Path.GetUnresolvedProviderPathFromPSPath($resolvedTargetDir)
    $resolvedOutputDir = if ($OutputDir) {
        $OutputDir
    }
    else {
        Join-Path $resolvedTargetDir 'portable'
    }

    [void](Get-HostTargetInfo)
    Push-Location -LiteralPath $repoRoot
    try {
        $before = git rev-parse HEAD
        if ($LASTEXITCODE) { throw 'Cannot identify build revision' }
        $dirtyBefore = [bool](git status --short)
        if ($LASTEXITCODE) { throw 'Cannot establish build status' }
        & cargo build --release --locked -p pinara --target-dir $resolvedTargetDir
        if ($LASTEXITCODE -ne 0) {
            throw "Locked release build failed with exit code $LASTEXITCODE"
        }
        if ((git rev-parse HEAD) -ne $before -or $dirtyBefore -ne [bool](git status --short) -or $LASTEXITCODE) {
            throw 'Source revision or checkout status changed during build'
        }
    }
    finally {
        Pop-Location
    }

    $binaryPath = Join-Path $resolvedTargetDir 'release\pinara.exe'
    New-PinaraPortablePackage `
        -RepoRoot $repoRoot `
        -ReleaseBinaryPath $binaryPath `
        -OutputDir $resolvedOutputDir `
        -WithInstaller:$WithInstaller `
        -Verify:$Verify
}

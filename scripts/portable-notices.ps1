# Run from the workspace root, after the locked Windows build.
function Get-PinaraCargoPackages([string]$Edges) {
    $tree = & cargo tree --locked -p pinara --target $script:ExpectedTarget -e $Edges --prefix none --format '{p}'
    if ($LASTEXITCODE) { throw "cargo tree failed for $Edges" }
    $packages = @{}
    foreach ($row in $tree) {
        if ($row -notmatch '^([\w-]+) v(\S+)') { throw "Unexpected cargo tree entry: $row" }
        $packages["$($Matches[1])-$($Matches[2])"] = $true
    }
    return $packages
}

function Write-PinaraNotices($Meta, $Root, $Commit, $Dirty) {
    $all = Get-PinaraCargoPackages 'normal,build'
    $normal = Get-PinaraCargoPackages 'normal,no-proc-macro'
    $licenses = Join-Path $Root 'licenses'
    [void][IO.Directory]::CreateDirectory($licenses)
    Copy-Item -LiteralPath "$PSScriptRoot/../licenses/Apache-2.0.txt","$PSScriptRoot/../licenses/supplemental.txt" -Destination $licenses
    $extra = Get-Content "$licenses/supplemental.txt" -Raw -Encoding utf8
    $source = Join-Path $Root 'source'
    [void][IO.Directory]::CreateDirectory($source)
    if (!$Dirty) {
        & git archive --format=zip "--output=$source/pinara-$Commit.zip" $Commit
        if ($LASTEXITCODE) { throw 'Could not archive the build commit' }
    }
    $sourceNote = if ($Dirty) {
        "Local build with uncommitted changes against $Commit. Do not redistribute. HEAD alone does not reproduce this build."
    } else {
        "Complete Pinara source and build scripts for $Commit are in source/pinara-$Commit.zip."
    }
    $index = [Collections.Generic.List[string]]::new()
    $index.Add(@"
# Pinara third-party notices

$sourceNote

Build on Windows x64 MSVC with cargo build --release --locked -p pinara.
Cargo.lock identifies each dependency by version and checksum. The links below
retrieve the published source archives. See docs/licensing.md for rebuilding.
The application is GPL-3.0-only. The WeftLeaf renderer (pinara-markdown)
separately declares MIT OR Apache-2.0. The Apache terms are in licenses/Apache-2.0.txt.

## Components and assets

* The executable statically links libusb 1.0.27 (LGPL-2.1-or-later).
  See licenses/libusb-COPYING and source/libusb1-sys-0.7.0.crate for the
  library, copyright notices, and build script. To relink, unpack that
  tar.gz archive, modify libusb, and build Pinara with the Cargo path
  override in docs/licensing.md. Modification and debugging of the library
  are permitted under the applicable license.
* Unmodified option-ext source is in source/option-ext-0.2.0.crate (MPL-2.0).
* gpui-kit-assets embeds Lucide (ISC) and Feather-derived icons (MIT).
  See licenses/LICENSE-LUCIDE. GPUI D3D11 shaders are built from the
  gpui-pre-d3d11 HLSL sources. GPUI adapts Microsoft Terminal text rendering.
  See licenses/supplemental.txt for the latter and query grammar notices.
* licenses/crates.txt reproduces upstream notices. Supplemental texts cover
  omissions in published archives. For alternative licenses we use Apache-2.0
  when offered, then MIT when offered. All AND conditions apply, including
  WHATWG BSD terms for encoding_rs and Unicode terms for unicode-ident.
  Rust library notices are provided under licenses/rust.

## Locked Windows packages

Normal indicates a non-proc-macro dependency path, not proof of linked code.
The inventory also covers build tools and procedural macros. Test-only and
other-platform dependencies are excluded.

| Package source | Dependency path | Upstream license |
| --- | --- | --- |
"@)
    $texts = [Text.StringBuilder]::new()
    $embedded = @{
        'regex-syntax' = @('src/unicode_tables/LICENSE-UNICODE')
        'ring' = @('src/polyfill/once_cell/LICENSE-APACHE', 'src/polyfill/once_cell/LICENSE-MIT', 'third_party/fiat/LICENSE')
        'tracing-core' = @('src/spin/LICENSE')
        'tree-sitter' = @('src/unicode/LICENSE', 'src/wasm-stdlib/libc/LICENSE')
    }
    foreach ($pkg in ($Meta.packages | Sort-Object name,version -CaseSensitive -Culture 'en-US')) {
        $key = "$($pkg.name)-$($pkg.version)"
        if (!$all.ContainsKey($key)) { continue }
        $all.Remove($key)
        if ($pkg.id -in $Meta.workspace_members) { continue }
        if ($pkg.source -ne 'registry+https://github.com/rust-lang/crates.io-index') {
            throw "Unreviewed source for $key"
        }
        $dir = Split-Path $pkg.manifest_path
        $license = $pkg.license
        if ($key -eq 'tree-sitter-graphql-0.1.0' -and $pkg.license_file -eq 'LICENSE' -and
            (Get-Content "$dir/LICENSE" -Raw).Contains('Copyright (c) 2025 Joohwan Oh')) {
            $license = 'MIT (LICENSE)'
        }
        if (!$license) { throw "Review license-file for $key" }
        $kind = if ($normal.ContainsKey($key)) { 'normal' }
            elseif ('proc-macro' -in $pkg.targets.kind) { 'proc-macro' }
            else { 'build / macro dependency' }
        $url = "https://static.crates.io/crates/$($pkg.name)/$key.crate"
        $index.Add("| [$key]($url) | $kind | $license |")
        $files = @(Get-ChildItem -LiteralPath $dir -File |
            Where-Object Name -Match '^(unlicen[cs]e|licen[cs]e|copying|copyright|notice|authors)' |
            Sort-Object Name -Culture 'en-US')
        if (!($files | Where-Object Name -Match '^(unlicen[cs]e|licen[cs]e|copying)') -and $license -notmatch 'Apache-2.0' -and !$extra.Contains("=== $key ")) {
            throw "Missing license text for $key"
        }
        foreach ($file in $files) {
            [void]$texts.AppendLine("=== $key / $($file.Name) ===")
            [void]$texts.AppendLine([IO.File]::ReadAllText($file.FullName))
        }
        foreach ($path in $embedded[$pkg.name]) {
            [void]$texts.AppendLine("=== $key / $path ===")
            [void]$texts.AppendLine([IO.File]::ReadAllText((Join-Path $dir $path)))
        }
        if ($key -eq 'gpui-kit-assets-0.13.0') {
            Copy-Item "$dir/LICENSE-LUCIDE" $licenses
        }
        if ($key -eq 'libusb1-sys-0.7.0') {
            Copy-Item "$dir/libusb/COPYING" "$licenses/libusb-COPYING"
        }
        if ($key -in 'libusb1-sys-0.7.0','option-ext-0.2.0') {
            $registry = Split-Path $dir
            $cache = Join-Path (Split-Path (Split-Path $registry)) 'cache' (Split-Path $registry -Leaf)
            $archive = Join-Path $cache "$key.crate"
            $lock = Get-Content Cargo.lock -Raw
            $pattern = '(?m)^name = "' + [regex]::Escape($pkg.name) + '"\r?\nversion = "' +
                [regex]::Escape($pkg.version) + '"\r?\nsource = [^\n]+\nchecksum = "([a-f0-9]{64})"'
            if ($lock -notmatch $pattern -or (Get-Sha256Hex $archive) -ne $Matches[1]) {
                throw "Source checksum mismatch for $key"
            }
            Copy-Item -LiteralPath $archive $source
        }
    }
    if ($all.Count) { throw "Missing metadata: $($all.Keys -join ', ')" }
    $rustDocs = Join-Path (& rustc --print sysroot) 'share/doc/rust'
    Copy-Item "$rustDocs/licenses" "$licenses/rust" -Recurse
    Copy-Item "$rustDocs/COPYRIGHT-library.html" "$licenses/rust"
    Write-Utf8File "$licenses/crates.txt" $texts.ToString()
    Write-Utf8File "$Root/THIRD_PARTY_NOTICES.md" ([string]::Join([Environment]::NewLine, $index) + [Environment]::NewLine)
}

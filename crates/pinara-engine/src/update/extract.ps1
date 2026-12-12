$ErrorActionPreference = 'Stop'
Add-Type -AssemblyName System.IO.Compression.FileSystem
$zip = [IO.Path]::Combine($PWD.Path, 'update.zip')
$stream = [IO.File]::OpenRead($zip)
try {
    if ((Get-FileHash -InputStream $stream -Algorithm SHA256).Hash -ne $env:PINARA_SHA256) {
        throw 'Invalid release digest'
    }
    $archive = [IO.Compression.ZipFile]::OpenRead($zip)
    try {
        $total = 0L
        foreach ($entry in $archive.Entries) {
            $total += $entry.Length
            if ($total -gt 1GB -or $entry.FullName -match '(^|[/\\])\.\.([/\\]|$)|^[/\\]|:') {
                throw 'Invalid archive entry'
            }
        }
    } finally { $archive.Dispose() }
    [IO.Compression.ZipFile]::ExtractToDirectory($zip, [IO.Path]::Combine($PWD.Path, 'unpacked'))
} finally { $stream.Dispose() }

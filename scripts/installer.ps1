function New-PinaraInstaller($Root, $Version, $Output) {
    $compiler = Join-Path ${env:ProgramFiles(x86)} 'NSIS/makensis.exe'
    if (!(Test-Path -LiteralPath $compiler)) {
        $compiler = (Get-Command makensis.exe -ErrorAction Stop).Source
    }
    $cleanup = Join-Path (Split-Path $Root) 'uninstall.nsh'
    $commands = foreach ($item in Get-ChildItem -LiteralPath $Root -Recurse | Sort-Object FullName -Descending) {
        $name = [IO.Path]::GetRelativePath($Root, $item.FullName)
        if ($name -eq 'pinara.exe') { continue }
        if ($name -match '[$"]') { throw "Unsupported installer filename: $name" }
        # The commit in the source archive name changes with every in-app update.
        if ($name -match '^source\\pinara-[0-9a-f]{40}\.zip$') {
            $name = 'source\pinara-' + ('?' * 40) + '.zip'
        }
        $verb = if ($item.PSIsContainer) { 'RMDir' } else { 'Delete' }
        '{0} "$INSTDIR\{1}"' -f $verb, $name
    }
    Set-Content -LiteralPath $cleanup -Value $commands -Encoding utf8BOM
    & $compiler /V2 /WX "/DPAYLOAD=$Root" "/DVERSION=$Version" "/DOUTPUT=$Output" "/DCLEANUP=$cleanup" "$PSScriptRoot/pinara.nsi" | Out-Host
    if ($LASTEXITCODE) { throw "NSIS build failed: $LASTEXITCODE" }
    $hash = Get-Sha256Hex $Output
    Write-Utf8File "$Output.sha256" "$hash *$(Split-Path $Output -Leaf)`n"
}

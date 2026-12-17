# Baut EasyTalk im Release-Modus. Ergebnis: genau EINE Datei, .\dist\EasyTalk.exe
# (Icon, Bilder und Toene sind eingebettet, die C-Laufzeit ist statisch gelinkt -
# es werden keine DLLs oder sonstigen Dateien daneben benoetigt).
# Aufruf:  .\build.ps1
Set-Location $PSScriptRoot
$env:Path = "$env:USERPROFILE\.cargo\bin;$env:Path"

# cargo schreibt Fortschritt nach stderr; nur der Exit-Code zaehlt.
cmd /c "cargo build --release 2>&1"
if ($LASTEXITCODE -ne 0) { Write-Host "Build fehlgeschlagen"; exit $LASTEXITCODE }

# dist leeren, damit dort wirklich nur die .exe liegt
if (Test-Path dist) { Remove-Item dist -Recurse -Force }
New-Item -ItemType Directory -Force dist | Out-Null
Copy-Item target\release\easytalk.exe dist\EasyTalk.exe -Force
$size = [math]::Round((Get-Item dist\EasyTalk.exe).Length / 1MB, 1)
Write-Host "Fertig: dist\EasyTalk.exe ($size MB) - einzelne Datei, keine weiteren Dateien noetig"

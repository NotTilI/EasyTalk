# Builds EasyTalk in release mode. Result: exactly ONE file, .\dist\EasyTalk.exe
# (icon, images and sounds are embedded, the C runtime is linked statically -
# no DLLs or other files are needed next to it).
# Usage:  .\build.ps1
Set-Location $PSScriptRoot
$env:Path = "$env:USERPROFILE\.cargo\bin;$env:Path"

# cargo writes progress to stderr; only the exit code matters.
cmd /c "cargo build --release 2>&1"
if ($LASTEXITCODE -ne 0) { Write-Host "Build failed"; exit $LASTEXITCODE }

# empty dist so that only the .exe is in it
if (Test-Path dist) { Remove-Item dist -Recurse -Force }
New-Item -ItemType Directory -Force dist | Out-Null
Copy-Item target\release\easytalk.exe dist\EasyTalk.exe -Force
$size = [math]::Round((Get-Item dist\EasyTalk.exe).Length / 1MB, 1)
Write-Host "Done: dist\EasyTalk.exe ($size MB) - single file, nothing else needed"

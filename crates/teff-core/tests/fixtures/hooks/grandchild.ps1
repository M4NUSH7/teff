$p = Start-Process -FilePath powershell.exe -ArgumentList '-NoProfile','-Command','Start-Sleep -Seconds 60' -PassThru -WindowStyle Hidden
Set-Content -Path (Join-Path $env:TEFF_PROJECT_ROOT 'grandchild.pid') -Value $p.Id
Start-Sleep -Seconds 60

[Console]::Error.WriteLine('first-marker')
$line = 'x' * 1000
1..2000 | ForEach-Object { [Console]::Error.WriteLine($line) }
[Console]::Error.WriteLine('last words')
exit 3

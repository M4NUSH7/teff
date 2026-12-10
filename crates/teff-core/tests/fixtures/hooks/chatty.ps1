$line = 'x' * 1000
1..2000 | ForEach-Object { [Console]::Error.WriteLine($line) }
[Console]::Out.Write('{"decision":"deny","reason":"chatty"}')

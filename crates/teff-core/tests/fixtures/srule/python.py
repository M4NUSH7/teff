eval(user)
exec(user)
eval("safe")
subprocess.run(["ls"])
subprocess.run("ls " + x)
def dangerous(value):
    if value:
        eval(value)
def safe(value):
    eval(value)
x = x + 1
y = x + 1
send("first", "second")
send()

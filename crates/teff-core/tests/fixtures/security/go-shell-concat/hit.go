package main

import "os/exec"

func run(dir string) {
	exec.Command("sh", "-c", "ls "+dir).Run()
}

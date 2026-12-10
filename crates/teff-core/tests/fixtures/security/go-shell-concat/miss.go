package main

import "os/exec"

func run(dir string) {
	exec.Command("ls", dir).Run()
}

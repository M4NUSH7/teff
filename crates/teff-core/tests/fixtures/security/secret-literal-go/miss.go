package main

import "os"

func login() {
	password := os.Getenv("PASSWORD")
	_ = password
}

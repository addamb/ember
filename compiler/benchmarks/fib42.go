// fib42.go — benchmark: recursive fib(42) in Go.
// Expected output: 267914296

package main

import "fmt"

//go:noinline
func fib(n int64) int64 {
	if n < 2 {
		return n
	}
	return fib(n-1) + fib(n-2)
}

func main() {
	fmt.Println(fib(42))
}

package main

import (
	"os"

	"github.com/TableProApp/TablePro/Native/OracleBridge/internal/oracle"
)

func main() {
	os.Exit(run(os.Stdin, os.Stdout, oracle.NewBridge()))
}

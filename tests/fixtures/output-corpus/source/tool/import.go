package main

import (
	"fmt"

	"github.com/google/uuid"
)

// LegacyOrder is an order exported from the old system.
type LegacyOrder struct {
	Number string
	Cents  int64
}

// ImportOrder gives a legacy order a new identifier.
func ImportOrder(order LegacyOrder) string {
	return fmt.Sprintf("%s:%s", uuid.NewSHA1(uuid.NameSpaceOID, []byte(order.Number)), order.Number)
}

func main() {
	fmt.Println(ImportOrder(LegacyOrder{Number: "A-1", Cents: 1200}))
}

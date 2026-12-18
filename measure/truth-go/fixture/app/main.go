package main

import (
	"fmt"

	"example.com/fixture/shape"
)

func main() {
	c := shape.NewCircle(2)
	n := shape.Named{Circle: c, Label: "n"}
	fmt.Println(c.Area(), n.Area())
	total := shape.
		NewCircle(3).
		Area()
	fmt.Println(total, shape.WinOnly())
	run()
}

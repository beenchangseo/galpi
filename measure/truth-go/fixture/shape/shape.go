// Package shape is material for checking the truth generator's answers against hand-written answers (expected.jsonl).
package shape

import "strings"

// Shape is the target of calls through an interface.
type Shape interface {
	Area() float64
}

type Circle struct {
	R float64
}

type Meters float64

func NewCircle(r float64) Circle {
	return Circle{R: clamp(r)}
}

func clamp(r float64) float64 {
	if r < 0 {
		return 0
	}
	return r
}

func Describe(s Shape) string {
	return strings.ToUpper(label(s.Area()))
}

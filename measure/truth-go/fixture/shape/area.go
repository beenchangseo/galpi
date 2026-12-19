package shape

import "strconv"

// Area is a method written in a file other than the type's (shape.go).
func (c Circle) Area() float64 {
	return square(c.R) * 3
}

func square(x float64) float64 { return x * x }

func label(a float64) string {
	return strconv.FormatFloat(float64(Meters(a)), 'f', 1, 64)
}

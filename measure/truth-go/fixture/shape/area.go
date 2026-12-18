package shape

import "strconv"

// Area 는 타입(shape.go)과 다른 파일에 적은 메서드다.
func (c Circle) Area() float64 {
	return square(c.R) * 3
}

func square(x float64) float64 { return x * x }

func label(a float64) string {
	return strconv.FormatFloat(float64(Meters(a)), 'f', 1, 64)
}

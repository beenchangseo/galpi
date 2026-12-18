// Package shape 는 정답 생성기의 답을 손으로 적은 답(expected.jsonl)과 맞춰 보는 자료다.
package shape

import "strings"

// Shape 는 인터페이스를 거친 호출의 대상이다.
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

package main

import "example.com/fixture/shape"

var hook = func(s string) int { return len(s) }

type celsius float64

func run() {
	c := shape.NewCircle(1)
	var s shape.Shape = c
	area := c.Area
	_ = area() + s.Area() + c.Area()
	h := shape.Hooks{OnDone: func(string) {}}
	h.OnDone("x")
	twice := func(f func() float64) float64 {
		return f() + aliased()
	}
	_ = twice(area)
	_ = shape.Map[float64, celsius]([]float64{1}, func(x float64) celsius { return celsius(x) })
	_ = shape.First[int]([]int{hook("a")})
	fs := []func() string{dotted}
	_ = fs[0]()
	_ = func() int { return 1 }()
	_ = pick()()
	_ = []byte((dotted)())
	_ = shape.Circle.Area(c)
//line generated.y:100
	_ = hook("b")
}

func pick() func() string { return dotted }

func later() {
	defer shape.NewCircle(1).Area()
	go run()
}

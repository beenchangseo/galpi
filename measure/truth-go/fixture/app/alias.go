package main

import sh "example.com/fixture/shape"

func aliased() float64 {
	return float64(sh.Meters(sh.NewCircle(1).Area()))
}

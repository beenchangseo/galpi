package main

import . "example.com/fixture/shape"

func dotted() string {
	return Describe(NewCircle(1))
}

package shape

import "testing"

func TestSquare(t *testing.T) {
	if square(2) != 4 {
		t.Fatal("square")
	}
}

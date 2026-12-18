package shape_test

import (
	"testing"

	"example.com/fixture/shape"
	"example.com/fixture/shape/testdata/unit"
)

func TestArea(t *testing.T) {
	c := shape.NewCircle(unit.One())
	if c.Area() <= 0 {
		t.Error(shape.Describe(c))
	}
}

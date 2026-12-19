// A package only tests use. Under testdata it is not matched by ./..., and it is read only when a test imports it.
package unit

func One() float64 { return scale(1) }

func scale(v float64) float64 { return v }

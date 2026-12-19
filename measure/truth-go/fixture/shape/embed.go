package shape

// Named embeds Circle and inherits Area.
type Named struct {
	Circle
	Label string
}

// Hooks has a field of function type.
type Hooks struct {
	OnDone func(string)
}

func Map[T, U any](xs []T, f func(T) U) []U {
	out := make([]U, 0, len(xs))
	for _, x := range xs {
		out = append(out, f(x))
	}
	return out
}

func First[T any](xs []T) T {
	return xs[0]
}

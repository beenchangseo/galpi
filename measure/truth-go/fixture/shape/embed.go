package shape

// Named 는 Circle 을 끼워 넣어 Area 를 물려받는다.
type Named struct {
	Circle
	Label string
}

// Hooks 는 함수 타입 필드를 가진다.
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

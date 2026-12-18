// 시험만 가져다 쓰는 패키지다. testdata 아래라 ./... 에 걸리지 않고, 시험이 가져다 쓸 때만 읽힌다.
package unit

func One() float64 { return scale(1) }

func scale(v float64) float64 { return v }

package shape

import "C"

// C 를 가져온 파일이다. cgo 를 끈 빌드에서 빠진다.
func Native() float64 { return 4 }

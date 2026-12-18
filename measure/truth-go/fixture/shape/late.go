package shape

//go:build windows

// 빌드 줄이 package 문 뒤에 있어 빌드 조건이 아니다. 파일은 빌드에 남는다.
func lateLine() float64 { return 2 }

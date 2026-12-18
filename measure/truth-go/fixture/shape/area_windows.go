//go:build windows

package shape

// 빌드 조건으로 빠지는 파일이다. 여기의 호출은 정답에 없고, 여기의 선언을 부른 호출은 풀리지 않는다.
func WinOnly() float64 {
	return square(2)
}

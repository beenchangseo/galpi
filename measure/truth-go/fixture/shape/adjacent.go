// +build windows
package shape

// 옛 빌드 줄 바로 다음 줄이 package 문이다. 빈 줄이 없어 빌드 조건이 아니고, 파일은 빌드에 남는다.
func adjacentLine() float64 { return 3 }

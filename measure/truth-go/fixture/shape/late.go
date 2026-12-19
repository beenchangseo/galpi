package shape

//go:build windows

// The build line comes after the package statement, so it is not a build constraint. The file stays in the build.
func lateLine() float64 { return 2 }

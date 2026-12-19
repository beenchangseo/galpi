//go:build windows

package shape

// A file excluded by its build constraint. Calls here are not in the truth, and calls to declarations here do not resolve.
func WinOnly() float64 {
	return square(2)
}

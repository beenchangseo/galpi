package shape

import "C"

// A file that imports C. A build with cgo off excludes it.
func Native() float64 { return 4 }

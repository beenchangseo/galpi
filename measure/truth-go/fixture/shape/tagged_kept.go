// +build linux,!cgo darwin

package shape

// A file whose old-style build line selects linux. It stays in the build. A comma means "and" and a space means "or".
func taggedIn() float64 { return 1 }

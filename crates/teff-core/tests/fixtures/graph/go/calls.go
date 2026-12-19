// calls: Caller -> Callee
package graph

func Callee() {}

func Caller() {
	Callee()
}

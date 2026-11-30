module example.org/app

go 1.22

require (
	github.com/x/lib v1.3.0
	github.com/x/local v0.1.0
)

replace github.com/x/local => ../local

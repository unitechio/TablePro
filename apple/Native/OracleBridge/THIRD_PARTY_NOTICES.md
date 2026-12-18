# Third-party notices

The Oracle bridge builds with `CGO_ENABLED=0` into the
`tablepro-oracle-helper` executable, so everything below is statically
linked into it. The versions are the ones `go.mod` and `go.sum` pin.

| Component | Version | License | Copyright |
| --- | --- | --- | --- |
| [go-ora](https://github.com/sijms/go-ora) | v2.9.0 | MIT | 2020 Samy Sultan |
| [Go runtime and standard library](https://go.dev) | go1.27.5 | BSD-3-Clause | 2009 The Go Authors |

The Go standard library vendors golang.org/x/crypto, x/net, x/sys and
x/text. They carry the same BSD-3-Clause notice from The Go Authors as the
standard library itself.

The full license texts:

- go-ora: <https://github.com/sijms/go-ora/blob/v2.9.0/LICENSE>
- Go: <https://github.com/golang/go/blob/go1.27.5/LICENSE>

// A Go module's public API, read with the standard library's go/parser (nothing built, nothing run).
//
// argv: the module directory. Prints {"items": [...], "problems": [[file, why], ...]}: each item as bitx's ApiItem,
// signatures in the form bitx compares (`Name(a: T, ...rest: U): R`).
//
// The API is every importable package's exported declarations: the module's root package by their names, another
// package's as `<dir>/<Name>` (`fx/Rate`). Not API: `internal/` packages (nothing outside the module can import
// them), `main` packages, test files, and the directories the go command ignores (vendor, testdata, `.x`, `_x`)
// or that hold a module of their own. A declaration repeated across build-constrained files (`x_linux.go`,
// `x_windows.go`) is read once, from the first file: the API doesn't depend on the machine reading it.
package main

import (
	"encoding/json"
	"go/ast"
	"go/parser"
	"go/token"
	"go/types"
	"os"
	"path/filepath"
	"sort"
	"strconv"
	"strings"
)

type member struct {
	Name      string `json:"name"`
	Kind      string `json:"kind"`
	Signature string `json:"signature"`
}

type item struct {
	Name                string   `json:"name"`
	Kind                string   `json:"kind"`
	Signature           string   `json:"signature"`
	File                string   `json:"file"`
	Summary             string   `json:"summary"`
	Members             []member `json:"members,omitempty"`
	Implemented         bool     `json:"implemented,omitempty"`
	ConsumerImplemented bool     `json:"consumer_implemented,omitempty"`
}

var (
	root     string
	problems = [][2]string{}
)

func rel(p string) string {
	r, err := filepath.Rel(root, p)
	if err != nil {
		return p
	}
	return filepath.ToSlash(r)
}

func ignoredDir(name string) bool {
	return name == "vendor" || name == "testdata" || name == "internal" || strings.HasPrefix(name, ".") || strings.HasPrefix(name, "_") || name == "node_modules"
}

func expr(e ast.Expr) string {
	if e == nil {
		return ""
	}
	return types.ExprString(e)
}

func typeParams(fl *ast.FieldList) string {
	if fl == nil || len(fl.List) == 0 {
		return ""
	}
	var parts []string
	for _, f := range fl.List {
		for _, n := range f.Names {
			parts = append(parts, n.Name+" "+expr(f.Type))
		}
	}
	return "<" + strings.Join(parts, ", ") + ">"
}

// params renders a parameter list: `a: int, b: string, ...rest: T` (unnamed ones by position: `_1: int`)
func params(fl *ast.FieldList) string {
	if fl == nil {
		return ""
	}
	var parts []string
	i := 0
	for _, f := range fl.List {
		t := f.Type
		rest := ""
		if el, ok := t.(*ast.Ellipsis); ok {
			rest = "..."
			t = el.Elt
		}
		ty := expr(t)
		if len(f.Names) == 0 {
			i++
			parts = append(parts, rest+"_"+strconv.Itoa(i)+": "+ty)
			continue
		}
		for _, n := range f.Names {
			i++
			name := n.Name
			if name == "_" {
				name = "_" + strconv.Itoa(i)
			}
			parts = append(parts, rest+name+": "+ty)
		}
	}
	return strings.Join(parts, ", ")
}

// results renders what a function returns, without the result names (not API): `: T`, `: (A, B)`, nothing.
func results(fl *ast.FieldList) string {
	if fl == nil || len(fl.List) == 0 {
		return ""
	}
	var ts []string
	for _, f := range fl.List {
		n := len(f.Names)
		if n == 0 {
			n = 1
		}
		for j := 0; j < n; j++ {
			ts = append(ts, expr(f.Type))
		}
	}
	if len(ts) == 1 {
		return ": " + ts[0]
	}
	return ": (" + strings.Join(ts, ", ") + ")"
}

func funcSig(name string, tparams *ast.FieldList, ft *ast.FuncType) string {
	return name + typeParams(tparams) + "(" + params(ft.Params) + ")" + results(ft.Results)
}

// receiverType is a method's receiver's type name: `*Pair[K, V]` → `Pair`.
func receiverType(e ast.Expr) string {
	switch t := e.(type) {
	case *ast.StarExpr:
		return receiverType(t.X)
	case *ast.ParenExpr:
		return receiverType(t.X)
	case *ast.IndexExpr:
		return receiverType(t.X)
	case *ast.IndexListExpr:
		return receiverType(t.X)
	case *ast.Ident:
		return t.Name
	}
	return ""
}

// embeddedName is an embedded field's name: its type's last identifier (`*io.Reader` → `Reader`).
func embeddedName(e ast.Expr) string {
	switch t := e.(type) {
	case *ast.StarExpr:
		return embeddedName(t.X)
	case *ast.SelectorExpr:
		return t.Sel.Name
	case *ast.IndexExpr:
		return embeddedName(t.X)
	case *ast.IndexListExpr:
		return embeddedName(t.X)
	case *ast.Ident:
		return t.Name
	}
	return ""
}

// literalType is the type of a constant's or variable's initializer when it says it: an untyped literal's kind, a
// composite literal's type, a conversion to a named type isn't guessed.
func literalType(e ast.Expr) string {
	switch v := e.(type) {
	case *ast.BasicLit:
		switch v.Kind {
		case token.INT:
			return "untyped int"
		case token.FLOAT:
			return "untyped float"
		case token.IMAG:
			return "untyped complex"
		case token.CHAR:
			return "untyped rune"
		case token.STRING:
			return "untyped string"
		}
	case *ast.Ident:
		if v.Name == "true" || v.Name == "false" {
			return "untyped bool"
		}
	case *ast.CompositeLit:
		return expr(v.Type)
	case *ast.UnaryExpr:
		if v.Op == token.AND {
			if c, ok := v.X.(*ast.CompositeLit); ok {
				return "*" + expr(c.Type)
			}
		}
		if v.Op == token.SUB || v.Op == token.ADD {
			return literalType(v.X)
		}
	case *ast.ParenExpr:
		return literalType(v.X)
	}
	return ""
}

type pkgAPI struct {
	prefix  string
	items   []*item
	byName  map[string]*item
	methods map[string][]member
	files   map[string]string
}

func (p *pkgAPI) add(it *item) {
	if _, dup := p.byName[it.Name]; dup {
		return
	}
	p.byName[it.Name] = it
	p.items = append(p.items, it)
}

func readPackage(dir, prefix string, files []string) *pkgAPI {
	p := &pkgAPI{prefix: prefix, byName: map[string]*item{}, methods: map[string][]member{}, files: map[string]string{}}
	fset := token.NewFileSet()
	seenMethod := map[string]bool{}
	for _, f := range files {
		file, err := parser.ParseFile(fset, f, nil, parser.SkipObjectResolution)
		if err != nil {
			msg := err.Error()
			if i := strings.Index(msg, "\n"); i >= 0 {
				msg = msg[:i]
			}
			problems = append(problems, [2]string{rel(f), msg})
			continue
		}
		if file.Name.Name == "main" {
			return nil
		}
		r := rel(f)
		for _, d := range file.Decls {
			switch decl := d.(type) {
			case *ast.FuncDecl:
				if !decl.Name.IsExported() {
					continue
				}
				if decl.Recv == nil || len(decl.Recv.List) == 0 {
					sig := funcSig(decl.Name.Name, decl.Type.TypeParams, decl.Type)
					p.add(&item{Name: decl.Name.Name, Kind: "function", Signature: sig, File: r, Summary: sig})
					continue
				}
				recv := receiverType(decl.Recv.List[0].Type)
				if !ast.IsExported(recv) || seenMethod[recv+"."+decl.Name.Name] {
					continue
				}
				seenMethod[recv+"."+decl.Name.Name] = true
				p.methods[recv] = append(p.methods[recv], member{Name: decl.Name.Name, Kind: "method", Signature: funcSig(decl.Name.Name, nil, decl.Type)})
			case *ast.GenDecl:
				lastType := ""
				for i, s := range decl.Specs {
					switch spec := s.(type) {
					case *ast.TypeSpec:
						if spec.Name.IsExported() {
							p.add(typeItem(spec, r))
						}
					case *ast.ValueSpec:
						// (a const group repeats the previous spec's type and expression: iota enums)
						ty := expr(spec.Type)
						if decl.Tok == token.CONST {
							if spec.Type == nil && len(spec.Values) == 0 && i > 0 {
								ty = lastType
							}
							lastType = ty
						}
						for j, n := range spec.Names {
							if !n.IsExported() {
								continue
							}
							t := ty
							if t == "" && j < len(spec.Values) {
								t = literalType(spec.Values[j])
							}
							word := "var"
							if decl.Tok == token.CONST {
								word = "const"
							}
							sig := word + " " + n.Name
							if t != "" {
								sig += ": " + t
							}
							p.add(&item{Name: n.Name, Kind: "variable", Signature: sig, File: r, Summary: sig})
						}
					}
				}
			}
		}
	}
	// methods onto their types
	for _, it := range p.items {
		ms := p.methods[it.Name]
		sort.SliceStable(ms, func(a, b int) bool { return ms[a].Name < ms[b].Name })
		it.Members = append(it.Members, ms...)
	}
	for _, it := range p.items {
		if prefix != "" {
			it.Name = prefix + it.Name
		}
	}
	return p
}

func typeItem(spec *ast.TypeSpec, file string) *item {
	name := spec.Name.Name
	tp := typeParams(spec.TypeParams)
	if spec.Assign.IsValid() {
		sig := "type " + name + tp + " = " + expr(spec.Type)
		return &item{Name: name, Kind: "type", Signature: sig, File: file, Summary: sig}
	}
	switch t := spec.Type.(type) {
	case *ast.StructType:
		sig := "type " + name + tp + " struct"
		it := &item{Name: name, Kind: "struct", Signature: sig, File: file, Summary: sig}
		for _, f := range t.Fields.List {
			if len(f.Names) == 0 {
				n := embeddedName(f.Type)
				if ast.IsExported(n) {
					it.Members = append(it.Members, member{Name: n, Kind: "property", Signature: n + ": " + expr(f.Type) + " (embedded)"})
				}
				continue
			}
			for _, n := range f.Names {
				if n.IsExported() {
					it.Members = append(it.Members, member{Name: n.Name, Kind: "property", Signature: n.Name + ": " + expr(f.Type)})
				}
			}
		}
		return it
	case *ast.InterfaceType:
		sealed := false
		var ms []member
		constraint := false
		for _, f := range t.Methods.List {
			if len(f.Names) == 0 {
				// an embedded interface (its methods come with it), or a constraint's type terms
				switch f.Type.(type) {
				case *ast.Ident, *ast.SelectorExpr, *ast.IndexExpr, *ast.IndexListExpr:
					n := expr(f.Type)
					ms = append(ms, member{Name: n, Kind: "method", Signature: "embeds " + n})
				default:
					constraint = true
				}
				continue
			}
			ft, ok := f.Type.(*ast.FuncType)
			if !ok {
				continue
			}
			for _, n := range f.Names {
				if !n.IsExported() {
					sealed = true
					continue
				}
				ms = append(ms, member{Name: n.Name, Kind: "method", Signature: funcSig(n.Name, nil, ft)})
			}
		}
		if constraint {
			sig := "type " + name + tp + " " + expr(spec.Type)
			return &item{Name: name, Kind: "type", Signature: sig, File: file, Summary: sig}
		}
		sig := "type " + name + tp + " interface"
		// any type outside the package can implement it - unless it has an unexported method only the package's own
		// types can have
		return &item{Name: name, Kind: "interface", Signature: sig, File: file, Summary: sig, Members: ms, ConsumerImplemented: !sealed, Implemented: sealed}
	default:
		sig := "type " + name + tp + " " + expr(spec.Type)
		return &item{Name: name, Kind: "type", Signature: sig, File: file, Summary: sig}
	}
}

func main() {
	root = os.Args[1]
	// package directory → its non-test Go files
	pkgs := map[string][]string{}
	filepath.WalkDir(root, func(p string, d os.DirEntry, err error) error {
		if err != nil {
			return nil
		}
		if d.IsDir() {
			if p != root {
				if ignoredDir(d.Name()) {
					return filepath.SkipDir
				}
				if _, err := os.Stat(filepath.Join(p, "go.mod")); err == nil {
					return filepath.SkipDir
				}
			}
			return nil
		}
		if strings.HasSuffix(p, ".go") && !strings.HasSuffix(p, "_test.go") {
			pkgs[filepath.Dir(p)] = append(pkgs[filepath.Dir(p)], p)
		}
		return nil
	})
	dirs := make([]string, 0, len(pkgs))
	for d := range pkgs {
		dirs = append(dirs, d)
	}
	sort.Slice(dirs, func(a, b int) bool { return rel(dirs[a]) < rel(dirs[b]) })
	items := []*item{}
	for _, d := range dirs {
		files := pkgs[d]
		sort.Strings(files)
		prefix := ""
		if r := rel(d); r != "." {
			prefix = r + "/"
		}
		if p := readPackage(d, prefix, files); p != nil {
			items = append(items, p.items...)
		}
	}
	json.NewEncoder(os.Stdout).Encode(map[string]interface{}{"items": items, "problems": problems})
}

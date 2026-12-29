"""A Python package's public API, read with the standard library's ast (nothing imported, nothing run).

argv: the project directory, its entry file (relative). Prints {"items": [...], "problems": [[file, why], ...]}:
each item as bitx's ApiItem - signatures in the form bitx compares (`name(a: T, b?: U, ...rest): R`).

The API is the entry module's: its `__all__` when it has one, else its public names (not `_x`) - its own
definitions and what it re-exports from its own package (`from .money import Money`). Names imported from other
packages are theirs, unless `__all__` lists them.
"""
import ast
import json
import os
import sys

ROOT = sys.argv[1]
MAIN = sys.argv[2]
problems = []
parsed = {}
EMPTY = ({}, None, {})
# each module's API, read once: a package's modules import each other many times over (`from .core import a`,
# `from .core import b`...), and re-reading the target per import is exponential in the import depth
apis = {}
# the modules being read. An import cycle back into one reads what it has so far (`provisional`, empty at first), and
# the module the cycle returns to is read again until that stops changing - every module of the cycle then sees
# the others' names whatever the order they're imported in. A result that read a module of a cycle still being read
# isn't final: kept only while nothing it read has changed since (`tentative`, by `generation`)
reading = set()
provisional = {}
tentative = {}
generation = [0]
# per module being read: the modules still being read its result depends on
cuts = []


def rel(path):
    return os.path.relpath(path, ROOT).replace(os.sep, "/")


def parse(path):
    if path in parsed:
        return parsed[path]
    try:
        with open(path, encoding="utf-8") as f:
            tree = ast.parse(f.read(), filename=path)
    except (OSError, SyntaxError, ValueError) as e:
        problems.append([rel(path), str(e).splitlines()[0] if str(e) else type(e).__name__])
        tree = None
    parsed[path] = tree
    return tree


def text(node):
    if node is None:
        return ""
    try:
        return ast.unparse(node)
    except Exception:  # (Python < 3.9: no unparse)
        return ""


def clip(value, limit=200):
    """A value too long to show in a declaration (a constant's whole literal): its first 200 characters, then `…`."""
    return value if len(value) <= limit else value[:limit] + "\u2026"


def assign_declaration(s):
    """`NAME: T = value` as written, the value clipped."""
    return text(s.target) + ": " + text(s.annotation) + (" = " + clip(text(s.value)) if s.value is not None else "")


def params(args, method):
    out = []
    positional = list(args.posonlyargs) + list(args.args)
    if method and positional and positional[0].arg in ("self", "cls"):
        positional = positional[1:]
    first_default = len(positional) - len(args.defaults)
    for i, a in enumerate(positional):
        ann = text(a.annotation)
        out.append(a.arg + ("?" if i >= first_default else "") + (": " + ann if ann else ""))
    if args.vararg is not None:
        ann = text(args.vararg.annotation)
        out.append("..." + args.vararg.arg + (": " + ann if ann else ""))
    # keyword-only: by name, so their order isn't API - written sorted
    kw = sorted(zip(args.kwonlyargs, args.kw_defaults), key=lambda p: p[0].arg)
    for a, default in kw:
        ann = text(a.annotation)
        out.append(a.arg + ("?" if default is not None else "") + (": " + ann if ann else ""))
    if args.kwarg is not None:
        ann = text(args.kwarg.annotation)
        out.append("..." + args.kwarg.arg + (": " + ann if ann else ""))
    return ", ".join(out)


def doc_of(node):
    try:
        d = ast.get_docstring(node)
    except Exception:
        d = None
    return d.strip() if d else None


def param_list(args, method):
    """The parameters as declared, for the API reference: [{name, type, default, optional, rest}]."""
    out = []
    positional = list(args.posonlyargs) + list(args.args)
    if method and positional and positional[0].arg in ("self", "cls"):
        positional = positional[1:]
    defaults = [None] * (len(positional) - len(args.defaults)) + list(args.defaults)
    for a, d in zip(positional, defaults):
        out.append(param(a, d))
    if args.vararg is not None:
        out.append(dict(param(args.vararg, None), name="*" + args.vararg.arg, rest=True))
    for a, d in zip(args.kwonlyargs, args.kw_defaults):
        out.append(param(a, d))
    if args.kwarg is not None:
        out.append(dict(param(args.kwarg, None), name="**" + args.kwarg.arg, rest=True))
    return out


def param(a, default):
    p = {"name": a.arg}
    ann = text(a.annotation)
    if ann:
        p["type"] = ann
    if default is not None:
        p["default"] = clip(text(default))
        p["optional"] = True
    return p


def reference(node, declaration=None, params=None, ty=None):
    """What the API reference shows: the doc comment, the declaration as written, its line, parameters, type."""
    r = {}
    d = doc_of(node) if isinstance(node, (ast.FunctionDef, ast.AsyncFunctionDef, ast.ClassDef)) else None
    if d:
        r["doc"] = d
    if declaration:
        r["declaration"] = declaration
    if getattr(node, "lineno", None):
        r["line"] = node.lineno
    if params:
        r["params"] = params
    if ty:
        r["type"] = ty
    decs = ["@" + text(d) for d in getattr(node, "decorator_list", [])]
    if decs:
        r["decorators"] = decs
    return r


def def_declaration(node, name=None, method=False):
    """`async def name(a: int, *, b: str = 'x') -> R` as written (the receiver kept: it's Python's own form)."""
    try:
        args = ast.unparse(node.args)
    except Exception:
        args = ""
    ret = text(node.returns)
    prefix = "async def " if isinstance(node, ast.AsyncFunctionDef) else "def "
    return "%s%s(%s)%s" % (prefix, name or node.name, args, " -> " + ret if ret else "")


def func_reference(node, method=False):
    return reference(node, def_declaration(node, method=method), param_list(node.args, method), text(node.returns))


def func_sig(name, node, method=False):
    ret = text(node.returns)
    return "%s(%s)%s" % (name, params(node.args, method), ": " + ret if ret else "")


def decorators(node):
    return [text(d).split("(")[0].split(".")[-1] for d in node.decorator_list]


def literal_type(value):
    if isinstance(value, ast.Constant):
        return type(value.value).__name__ if value.value is not None else "None"
    return {ast.List: "list", ast.Dict: "dict", ast.Tuple: "tuple", ast.Set: "set"}.get(type(value), "")


def class_item(node, name, path):
    bases = [text(b) for b in node.bases]
    simple = [b.split(".")[-1].split("[")[0] for b in bases]
    is_enum = any(b in ("Enum", "IntEnum", "StrEnum", "Flag", "IntFlag") for b in simple)
    # implemented by consumers: a Protocol, an ABC
    contract = any(b in ("Protocol", "ABC") for b in simple) or any(isinstance(k, ast.keyword) and k.arg == "metaclass" and text(k.value).endswith("ABCMeta") for k in node.keywords)
    dataclass = "dataclass" in decorators(node)
    members = []
    fields = []
    for s in node.body:
        if isinstance(s, (ast.FunctionDef, ast.AsyncFunctionDef)):
            decs = decorators(s)
            internal = s.name.startswith("_") and not (s.name.startswith("__") and s.name.endswith("__"))
            if s.name == "__init__":
                members.append({"name": "constructor", "kind": "constructor", "signature": func_sig("constructor", s, method=True), "reference": func_reference(s, method=True)})
                continue
            if s.name.startswith("__") and s.name.endswith("__") and s.name not in ("__call__", "__iter__", "__enter__", "__exit__", "__aenter__", "__aexit__", "__getitem__", "__len__", "__contains__"):
                continue
            if "property" in decs or "cached_property" in decs:
                ret = text(s.returns)
                members.append({"name": s.name, "kind": "getter", "signature": s.name + (": " + ret if ret else ""), "internal": internal, "reference": reference(s, "@property\n" + def_declaration(s), None, ret)})
                continue
            if any(d.endswith(".setter") for d in (text(d) for d in s.decorator_list)):
                continue
            # a contract's concrete methods are provided: implementers needn't write them
            optional = contract and "abstractmethod" not in decs
            shown = s.name + ("?" if optional else "")
            static = "staticmethod" in decs or "classmethod" in decs
            decl = "".join("@%s\n" % d for d in decs if d in ("staticmethod", "classmethod", "abstractmethod")) + def_declaration(s)
            members.append({"name": s.name, "kind": "method", "signature": func_sig(shown, s, method=not ("staticmethod" in decs)), "is_static": static, "internal": internal, "reference": dict(func_reference(s, method=not ("staticmethod" in decs)), declaration=decl)})
        elif isinstance(s, ast.AnnAssign) and isinstance(s.target, ast.Name):
            n = s.target.id
            ann = text(s.annotation)
            ref = reference(s, assign_declaration(s), None, ann)
            if ann.startswith("ClassVar"):
                members.append({"name": n, "kind": "property", "signature": n + ": " + ann, "is_static": True, "internal": n.startswith("_"), "reference": ref})
                continue
            members.append({"name": n, "kind": "property", "signature": n + (": " + ann if ann else ""), "internal": n.startswith("_"), "reference": ref})
            fields.append((n, ann, s.value is not None, clip(text(s.value)) if s.value is not None else None))
        elif isinstance(s, ast.Assign) and is_enum:
            for t in s.targets:
                if isinstance(t, ast.Name):
                    members.append({"name": t.id, "kind": "property", "signature": "%s = %s" % (t.id, text(s.value)), "reference": reference(s, None, None, None)})
    # a dataclass's generated __init__: its fields, in order (a default makes one optional)
    if dataclass and not any(m["kind"] == "constructor" for m in members):
        ps = ", ".join(n + ("?" if has_default else "") + (": " + ann if ann else "") for n, ann, has_default, _ in fields if not ann.startswith("ClassVar"))
        dc_params = [dict({"name": n}, **({"type": ann} if ann else {}), **({"default": value, "optional": True} if has_default else {})) for n, ann, has_default, value in fields if not ann.startswith("ClassVar")]
        members.append({"name": "constructor", "kind": "constructor", "signature": "constructor(%s)" % ps, "reference": {"params": dc_params, "declaration": "def __init__(self%s)" % "".join(", " + p["name"] + (": " + p["type"] if "type" in p else "") + (" = " + p["default"] if "default" in p else "") for p in dc_params)} if dc_params else {}})
    kind = "enum" if is_enum else "interface" if contract else "class"
    sig = "class %s%s" % (name, "(" + ", ".join(bases) + ")" if bases else "")
    decl = "".join("@%s\n" % text(d) for d in node.decorator_list) + sig
    return {"name": name, "kind": kind, "signature": sig, "file": rel(path), "summary": sig, "members": members, "consumer_implemented": contract, "reference": reference(node, decl)}


def module_file(base_dir, module, level):
    """The file of a relative import's module (`from ..x.y import z` in base_dir)."""
    d = base_dir
    for _ in range(level - 1):
        d = os.path.dirname(d)
    parts = module.split(".") if module else []
    p = os.path.join(d, *parts)
    for cand in (p + ".py", os.path.join(p, "__init__.py")):
        if os.path.isfile(cand):
            return cand
    return None


def depends_on(modules):
    if cuts:
        cuts[-1].update(modules)


def module_api(path):
    """name -> item for what the module defines and re-exports from its own package; and its __all__."""
    key = os.path.realpath(path)
    if key in apis:
        return apis[key]
    if key in reading:
        depends_on({key})
        return provisional.get(key, EMPTY)
    t = tentative.get(key)
    if t is not None and t[0] == generation[0]:
        depends_on(t[2])
        return t[1]
    reading.add(key)
    cycled = False
    try:
        # (a cycle's names settle within a few rounds - one per module of it at most: bounded all the same)
        for _ in range(32):
            cuts.append(set())
            try:
                result = read_module_api(path)
            finally:
                on = cuts.pop()
            if key in on:
                cycled = True
                if result != provisional.get(key, EMPTY):
                    provisional[key] = result
                    generation[0] += 1
                    continue
            break
    finally:
        reading.discard(key)
        provisional.pop(key, None)
    on.discard(key)
    if cycled:
        # (what was read while it was provisional is stale now)
        generation[0] += 1
    if on:
        tentative[key] = (generation[0], result, on)
        depends_on(on)
    else:
        apis[key] = result
    return result


def read_module_api(path):
    tree = parse(path)
    if tree is None:
        return {}, None, {}
    defs = {}
    foreign = {}
    exported = None
    base = os.path.dirname(path)
    for s in tree.body:
        if isinstance(s, (ast.FunctionDef, ast.AsyncFunctionDef)):
            sig = func_sig(s.name, s)
            defs[s.name] = {"name": s.name, "kind": "function", "signature": sig, "file": rel(path), "summary": sig, "reference": func_reference(s)}
        elif isinstance(s, ast.ClassDef):
            defs[s.name] = class_item(s, s.name, path)
        elif isinstance(s, (ast.Assign, ast.AnnAssign)):
            targets = s.targets if isinstance(s, ast.Assign) else [s.target]
            for t in targets:
                if not isinstance(t, ast.Name):
                    continue
                if t.id == "__all__" and s.value is not None:
                    try:
                        exported = [str(x) for x in ast.literal_eval(s.value)]
                    except Exception:
                        problems.append([rel(path), "__all__ isn't a literal list: read as every public name"])
                    continue
                ann = text(s.annotation) if isinstance(s, ast.AnnAssign) else literal_type(s.value)
                sig = t.id + (": " + ann if ann else "")
                defs[t.id] = {"name": t.id, "kind": "variable", "signature": sig, "file": rel(path), "summary": sig, "reference": reference(s, assign_declaration(s) if isinstance(s, ast.AnnAssign) else None, None, ann)}
        elif isinstance(s, ast.ImportFrom):
            if s.level == 0:
                for a in s.names:
                    foreign[a.asname or a.name] = "from %s import %s" % (s.module or "", a.name)
                continue
            target = module_file(base, s.module or "", s.level)
            if target is None:
                # `from . import submodule`: a module, not a name of one
                for a in s.names:
                    sub = module_file(base, ((s.module + ".") if s.module else "") + a.name, s.level)
                    if sub is not None:
                        defs[a.asname or a.name] = {"name": a.asname or a.name, "kind": "module", "signature": "module " + (a.asname or a.name), "file": rel(sub), "summary": "module"}
                continue
            sub_defs, sub_all, _ = module_api(target)
            for a in s.names:
                if a.name == "*":
                    names = sub_all if sub_all is not None else [n for n in sub_defs if not n.startswith("_")]
                    for n in names:
                        if n in sub_defs:
                            defs[n] = dict(sub_defs[n], name=n)
                    continue
                if a.name in sub_defs:
                    defs[a.asname or a.name] = dict(sub_defs[a.name], name=a.asname or a.name)
                elif target.endswith("__init__.py"):
                    # `from .pkg import submodule`
                    sub = module_file(os.path.dirname(target), a.name, 1)
                    if sub is not None:
                        defs[a.asname or a.name] = {"name": a.asname or a.name, "kind": "module", "signature": "module " + a.name, "file": rel(sub), "summary": "module"}
        elif isinstance(s, ast.Import):
            for a in s.names:
                foreign[a.asname or a.name.split(".")[0]] = "import " + a.name
    return defs, exported, foreign


def main():
    path = os.path.join(ROOT, MAIN)
    defs, exported, foreign = module_api(path)
    items = []
    if exported is not None:
        for n in exported:
            if n in defs:
                items.append(dict(defs[n], name=n))
            elif n in foreign:
                items.append({"name": n, "kind": "re-export", "signature": foreign[n], "file": rel(path), "summary": foreign[n]})
            else:
                problems.append([rel(path), "__all__ names %s, which it doesn't define or import" % n])
    else:
        items = [dict(d, name=n) for n, d in defs.items() if not n.startswith("_")]
    for i in items:
        for k in ("members",):
            i.setdefault(k, [])
        # (the doc comment is the item's and each member's own field, beside the reference)
        for x in [i] + i["members"]:
            d = x.get("reference", {}).get("doc")
            if d:
                x["doc"] = d
    # (then out of the references - a module read once shares them between the names it's imported by)
    for i in items:
        for x in [i] + i["members"]:
            x.get("reference", {}).pop("doc", None)
    # (a module of an import cycle is read more than once: its problems said once)
    said = []
    for p in problems:
        if p not in said:
            said.append(p)
    print(json.dumps({"items": items, "problems": said}))


main()

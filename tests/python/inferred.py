import functools, typing as t
from missing import thing, Mystery
class A:
    def h(self): ...
    def only_a(self): ...
class B(A):
    def h(self): ...
    def only_b(self): ...
for x1 in [A(), B()]:  #> A B
    x1.h()
for x2 in (A(), B()):  #> A B
    x2.h()  #> A.h B.h
for x3 in {"a": A(), "b": B()}.values():  #> A B
    x3.h()
d = {"a": A(), "b": A()}  #> A*2
d["a"].h()  #> A.h
for x4 in [A(), None]:  #> A
    x4.h()
def deco(fn):
    return fn
def deco_any(fn): return thing(fn)
def deco_star(fn):
    def inner(*args, **kw):
        return fn(*args, **kw)
    return inner
def deco_one(fn):
    def inner(x):
        return fn(x)
    return inner
@deco
def f1(): return A()  #> A
@deco_any
def f2(): return A()  #> A
@deco_star
def f3(): return A()  #> A
@deco_one
def f4(): return A()  #> A
@thing
def f5(): return A()  #> A
f1().h()  #> A.h f1
f2().h()  #> A.h f2
f3().h()  #> A.h f3
f4(1).h()  #> f4
f5().h()  #> A.h f5
def untyped(p, q=A(), r=None):  #> A
    p.h()
    q.h()  #> A.h
    if r is None:
        r = A()  #> A
    r.h()  #> A.h
    return p
untyped(A()).h()  #> A A.h untyped
untyped(B()).h()  #> B B.h untyped
class C(A):
    x = None
    def __init__(self):
        self.y = A()  #> A
        self.y = B()  #> B
        self.z = None
    def go(self):
        self.y.h()  #> A.h B.h
        self.y = A()  #> A
        self.y.h()  #> A.h
        self.z = B()  #> B
        self.z.h()  #> B.h
        self.x.h()  #> A.h
    def other(self):
        self.z.h()  #> B.h
        self.x = A()  #> A
class D(Mystery, A):
    def go(self):
        self.h()  #> A.h
        self.unknown()
D().h()  #> A.h D
class E(A, Mystery): ...
E().h()  #> A.h E
E().only_a()  #> A.only_a E
def loop(node):
    cur = A()  #> A
    while cur:
        cur.h()  #> A.h B.h
        cur = B()  #> B
def branches(c):
    if c:
        v = A()  #> A
    elif c > 1:
        v = B()  #> B
    else:
        raise ValueError
    v.h()  #> A.h B.h
    try:
        w = A()  #> A
    except Exception:
        w = B()  #> B
    w.h()  #> A.h B.h
    with open("x") as f:
        y = A()  #> A
    y.h()  #> A.h
def nested():
    v = A()  #> A
    def inner():
        v.h()  #> A.h
    def inner2():
        u.h()  #> B.h
    u = B()  #> B
    inner()  #> nested.inner
    return inner
nested()  #> nested
nested()()  #> nested
lam = lambda: A()  #> A
lam().h()  #> A.h lam
cls = A
cls().h()  #> A.h cls
def local():
    k = A
    k()
    k().h()  #> A.h
    m = f1
    m()
    m().h()  #> A.h
    g = A().h  #> A
    g()

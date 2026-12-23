"""Tables of values, what a declared type says of them, what a generator is sent, values that lead back to themselves, and `match`."""
import json
from typing import Any, Dict, Generator, Iterator, List, Optional, Sequence, Union


class A:
    def f(self): ...
    def g(self): ...


class B:
    def f(self): ...
    def h(self): ...


class C(A):
    def f(self): ...


def tables(no):
    cases = [(A(), "one"), (A(), "two")]  #> A*2
    for a, name in cases:
        a.f()  #> A.f
    for a, name in [(A(), 1), (A(), 2), (A(), 3)]:  #> A*3
        a.f()  #> A.f
    for a, name in [(A(), 1), (B(), 2)]:  #> A B
        a.f()
    for a, name in [(A(), 1), (A(), None)]:  #> A*2
        a.f()
    for a, name in [(A(), 1), (A(), "x")]:  #> A*2
        a.f()
    for a, b in [(A(), B()), (A(), B())]:  #> A*2 B*2
        a.f()  #> A.f
        b.f()  #> B.f
    for a, b in [(A(), B()), (B(), A())]:  #> A*2 B*2
        a.f()
        b.f()
    for a, b in ((A(), 1), (B(), 2)):  #> A B
        a.f()  #> A.f B.f
    for name, (a, b) in {"x": (A(), 1), "y": (A(), 2)}.items():  #> A*2
        a.f()  #> A.f
    for name, (a, b) in {"x": (A(), 1), "y": (B(), 2)}.items():  #> A B
        a.f()
    for row in [[A(), A()], [A()]]:  #> A*3
        for a in row:
            a.f()  #> A.f
    for row in [[A(), B()], [A()]]:  #> A*2 B
        for a in row:
            a.f()
    for make, name in [(A, "a"), (A, "b")]:
        make().f()  #> A.f
    for make, name in [(A, "a"), (B, "b")]:
        make().f()
    for a in [A(), B()]:  #> A B
        a.f()
    for a in [A(), C()]:  #> A C
        a.f()
    for a in [A(), None]:  #> A
        a.f()
    for a in (A(), B()):  #> A B
        a.f()  #> A.f B.f
    for a in {A(), B()}:  #> A B
        a.f()
    for a, name in {(A(), 1), (A(), 2)}:  #> A*2
        a.f()  #> A.f
    for a, name in [(A(), {"x": 1}), (A(), {})]:  #> A*2
        a.f()
    d = {"x": A(), "y": A()}  #> A*2
    d["x"].f()  #> A.f
    e = {"x": A(), "y": B()}  #> A B
    e["x"].f()
    e["y"].f()
    for a in e.values():
        a.f()
    m = {1: [(A(), 1)], 2: [(A(), 2)]}  #> A*2
    for a, b in m[1]:
        a.f()  #> A.f
    cs = [(A(), "x")] + [(A(), "y")]  #> A*2
    for a, b in cs:
        a.f()  #> A.f
    for i, (a, b) in enumerate([(A(), "x"), (A(), "y")]):  #> A*2
        a.f()  #> A.f
    for a, b in zip([A(), A()], [B(), B()]):  #> A*2 B*2
        a.f()  #> A.f
        b.f()  #> B.f
    for a, b in list([(A(), "x"), (A(), "y")]):  #> A*2
        a.f()  #> A.f
    for a, b in sorted([(A(), "x"), (A(), "y")]):  #> A*2
        a.f()  #> A.f
    for a, b in [(A(), "x"), (A(), "y")][1:]:  #> A*2
        a.f()  #> A.f
    for a in [x for x, y in [(A(), "x"), (A(), "y")]]:  #> A*2
        a.f()  #> A.f


def declared(d: Dict[str, List[Any]], no):
    a: List[A] = d.get("a", [])
    a[0].f()  #> A.f
    b: Sequence[A] = d["a"]
    b[0].f()  #> A.f
    c: List[A] = []
    c[0].f()  #> A.f
    e: Dict[str, A] = json.loads("")
    e["x"].f()  #> A.f
    f: Dict[str, Any] = {"x": A()}  #> A
    f["x"].f()
    g: Optional[List[A]] = d["a"]
    g[0].f()  #> A.f
    h: Union[List[A], Dict[str, A]] = d["a"]
    h[0].f()  #> A.f
    i: List[A] = list(no)
    i[0].f()  #> A.f
    j: List[Any] = [A()]  #> A
    j[0].f()
    k: Sequence[A] = [C()]  #> C
    k[0].f()  #> A.f
    l: Sequence[A] = no
    l[0].f()  #> A.f
    m: Iterator[A] = iter(no)
    next(m).f()  #> A.f


class Holder:
    def __init__(self, d: Dict[str, List[Any]]):
        self.a: List[A] = d["x"]
        self.b: List[A] = []

    def use(self, d: Dict[str, List[Any]], no):
        self.a[0].f()  #> A.f
        self.a = d["y"]
        self.a[0].f()  #> A.f
        self.b = [x for x in no]
        self.b[0].f()  #> A.f


def given() -> Generator[None, A, B]:
    a = yield
    a.f()  #> A.f
    b = yield None
    b.f()  #> A.f
    (yield).f()  #> A.f
    return B()  #> B


def through() -> Generator[None, None, None]:
    b = yield from given()  #> given
    b.f()  #> B.f


def untyped():
    a = yield
    a.f()


class Base:
    def __init__(self, right):
        self.right = right


class Over(Base):
    def go(self, no):
        if isinstance(self.right, A):
            self.right.f()
            self.right = self.right.f()
        self.right.f()


class Alone:
    def go(self):
        if isinstance(self.x, A):
            self.x.f()
            self.x = self.x.g()


def turn(n):
    return turn(n - 1)  #> turn


def use_turn():
    x = turn(3)  #> turn
    if isinstance(x, A):
        x.f()  #> A.f
    x.f()  #> A.f


def matched(left: object, right: object, no, u: Union[A, B]):
    match (left, right):
        case (_, A()):
            right.f()  #> A.f
        case (A(), _):
            left.f()  #> A.f
        case (A() as x, B() as y):
            x.f()  #> A.f
            y.f()  #> B.f
            left.f()  #> A.f
    match no:
        case A():
            no.f()  #> A.f
        case (A() as x, B() as y):
            x.f()  #> A.f
            y.f()  #> B.f
        case [A() as x, *_]:
            x.f()  #> A.f
        case {"x": A() as x}:
            x.f()  #> A.f
        case A() | B():
            no.f()  #> A.f B.f
        case B() as z:
            z.f()  #> B.f
    match u:
        case A():
            u.f()  #> A.f
        case _:
            u.f()  #> B.f
    match u, no:
        case A(), A():
            u.f()  #> A.f
            no.f()  #> A.f
        case B(), _:
            u.f()  #> B.f
    match [left, right]:
        case [A(), B()]:
            left.f()  #> A.f
            right.f()  #> A.f B.f

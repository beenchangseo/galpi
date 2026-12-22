from typing import Callable, Generic, Optional, TypeVar, overload, Union, Any
import functools
import contextlib

T = TypeVar("T")
R = TypeVar("R")


class A:
    @overload
    def pick(self, x: int) -> "A": ...
    @overload
    def pick(self, x: str) -> "B": ...
    def pick(self, x):
        return self

    @property
    def prop(self) -> "Callable[[], B]":
        return B

    @prop.setter
    def prop(self, v):
        pass

    if functools:
        def twice(self): ...
    else:
        def twice(self): ...

    def plain(self):
        return self

    hook = plain


class B(A):
    hook = None

    def pick2(self): ...


class Box:
    def __init__(self, v, w=None):
        self.v = v
        self.w = w


class Base2:
    def plain(self): ...
    def twice(self): ...


class C(Base2):
    plain = None


def deco(fn):
    @functools.wraps(fn)
    def inner(*args, **kw):
        return fn(*args, **kw)
    return inner


def deco2(fn):
    return A()  #> A


@deco
def one() -> A: ...


@deco2
def two(): ...


def use(a: A, b: B, c: C):
    a.pick(1).plain()  #> A.pick*3 A.plain
    a.pick("a").pick2()  #> A.pick*3 B.pick2
    a.prop()  #> A.prop*2
    a.prop().pick2()  #> A.prop*2 B.pick2
    a.twice()  #> A.twice*2
    a.hook()
    b.hook()
    c.plain()  #> Base2.plain
    Box(a).v.plain()  #> A.plain Box
    Box(b).v.pick2()  #> B.pick2 Box
    Box(a, b).w.pick2()  #> Box
    one().plain()  #> A.plain one
    two.plain()  #> A.plain
    A.plain(a).plain()  #> A.plain*2

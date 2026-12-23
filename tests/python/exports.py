import nowhere
import sys

if sys.version_info >= (3, 11):
    from typing import assert_never
else:
    def assert_never(value): ...
if sys.version_info < (3, 11):
    def only_old(): ...


class A:
    def a(self): ...


class B:
    def b(self): ...


one = A()  #> A
one = B()  #> B
try:
    two = A()  #> A
except ValueError:
    two = None
try:
    three = nowhere.x()
except ValueError:
    three = B()  #> B
nine = None
nine = A()  #> A
twelve = B()  #> B


def near():
    one.a()  #> A.a
    one.b()  #> B.b
    two.a()  #> A.a
    three.b()  #> B.b
    nine.a()  #> A.a
    twelve.b()  #> B.b

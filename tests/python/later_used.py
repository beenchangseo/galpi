import later
from later import helper, box, fresh, Base, call
from decorated import setup, plain


@setup.for_db("one")  #> register.for_db
def setup(url): ...


@setup.for_db("two")  #> register.for_db
def other(url): ...


def plain(): ...


def use():
    helper()  #> helper
    fresh()  #> helper
    box.table()  #> table
    call().area()  #> Shape.area call
    Base().own()  #> Base Base.own
    later.helper()  #> helper*2
    later.box.table()  #> table
    later.Base().own()  #> Base.own setup.Base
    later.call().area()  #> Shape.area setup.call
    setup.for_db("three")  #> register.for_db
    plain()  #> plain


def renamed():
    from later import fresh as newest
    newest()  #> helper

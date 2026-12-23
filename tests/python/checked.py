"""What checks leave of a value where the ways through them meet."""
from typing import Any, Generic, List, Optional, TypeVar, Union

T = TypeVar("T")


class Base:
    def copy(self): ...
    def own(self): ...


class Func(Base):
    def copy(self): ...


class Value(Base):
    def value(self): ...
    def own(self): ...


class Tuple(Func):
    def own(self): ...


class Order:
    def copy(self): ...
    def info(self): ...


class Item:
    def info(self): ...


class Page(Item):
    pass


# Of two classes not related, only if nothing else is left.
def unrelated(x: Value, y: Union[Order, Item, None], z: type[Union[Order, Item]], w: Union[Func, Order]):
    if isinstance(x, Tuple):
        x.copy()  #> Func.copy
        x.own()  #> Value.own
        x.value()  #> Value.value
    if isinstance(y, Page):
        y.info()  #> Item.info
    if issubclass(z, Page):
        z.info(None)  #> Item.info
    if isinstance(w, Order):
        w.copy()  #> Order.copy
    else:
        w.copy()  #> Func.copy


def assigned(xs: List[Union[Value, Order]], no):
    if no and isinstance(first := xs[0], Tuple):
        first.copy()  #> Func.copy Order.copy
    if not isinstance((last := xs[1]), Value):
        return last.info()  #> Order.info
    last.value()  #> Value.value


# What a check ruled out is not what the value may be.
def ruled_out(x, xs, no):
    if not no and isinstance(x, Item):
        return
    x.info()
    for one in xs:
        if isinstance(one, Order):
            one.info()  #> Order.info
        elif no and isinstance(one, Item):
            continue
        one.info()  #> Order.info


def either(x, no):
    if no or isinstance(x, Item):
        no()
    else:
        return
    x.info()  #> Item.info


def chain(x: Union[Order, Item, Value], no):
    if isinstance(x, Order):
        no()
    elif isinstance(x, Item):
        return
    x.info()  #> Order.info
    x.own()  #> Value.own


def last(x: Union[Order, Item, Value], no):
    if isinstance(x, Order):
        no()
    elif isinstance(x, Item):
        no()
    else:
        return
    x.info()  #> Item.info Order.info
    x.own()


def parts(x: Union[Order, Item, None], no, get):
    if isinstance(x, Order) and no:
        x.copy()  #> Order.copy
    else:
        x.info()  #> Item.info Order.info
    if no and isinstance(y := get(x), Order) and y.info():  #> Order.info
        y.copy()  #> Order.copy
    assert isinstance(x, (Item, Value)) and x.info()  #> Item.info
    x.info()  #> Item.info


# A check in a value that is not a condition holds no longer than the value, and leaves both ways.
def beside(x, no):
    y = isinstance(x, Order) and no
    x.info()  #> Order.info


class Many(Generic[T]):
    def one(self) -> T: ...
    def info(self): ...


def make(x):
    return Many()  #> Many


# Where only its arguments are unknown, a value is the declared type it fits.
class Holder:
    held: Union[Many[Item], Order]

    def set(self, x):
        self.held = make(x)  #> make
        self.held.info()  #> Many.info
        self.held.one().info()  #> Item.info Many.one
        self.held = x
        self.held.info()  #> Many.info Order.info

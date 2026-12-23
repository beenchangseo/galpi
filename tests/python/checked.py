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

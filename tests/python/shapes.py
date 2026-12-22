import contextlib
import dataclasses
import enum
import functools
from collections import OrderedDict, defaultdict
from typing import Any, Callable, Dict, Generic, Iterator, List, NamedTuple, Optional, ParamSpec, Protocol, Self, Tuple, Type, TypeVar, Union, overload

T = TypeVar("T")
V = TypeVar("V")
K = TypeVar("K", bound="Shape")
P = ParamSpec("P")


class Shape:
    kind: "Kind"

    def __init__(self, name: str = "", parent: "Optional[Shape]" = None):
        self.name = name
        self.parent = parent
        self.parts: List[Part] = []
        self.by_name = {}
        self.first = self.make()  #> Shape.make

    def make(self):
        return Part()  #> Part

    def copy(self) -> Self: ...
    def area(self): ...
    def __enter__(self): return self
    def __exit__(self, *error): ...
    def __iter__(self) -> "Iterator[Part]": ...
    def __getitem__(self, at) -> "Part": ...
    def __add__(self, other: "Shape") -> "Group": ...
    def __call__(self) -> "Part": ...

    @property
    def last(self): return self.parts[-1]

    @functools.cached_property
    def slow(self) -> "Group": ...

    @classmethod
    def build(cls): return cls()

    @staticmethod
    def load() -> "Group": ...

    @overload
    def pick(self, at: int) -> "Part": ...
    @overload
    def pick(self, at: str) -> "Group": ...
    def pick(self, at): ...


class Group(Shape):
    def area(self): ...
    def members(self): ...
    def make(self): return Group()  #> Group


class Part:
    def turn(self): ...
    def owner(self) -> Shape: ...


class Kind(enum.Enum):
    ROUND = 1

    def label(self): ...


class Pair(NamedTuple):
    one: Shape
    two: Part


@dataclasses.dataclass
class Record:
    shape: Shape
    group: Group = dataclasses.field(default_factory=Group)

    def save(self): ...


class Box(Generic[T]):
    def __init__(self, value: T):
        self.value = value

    def get(self) -> T: ...
    def map(self, by: Callable[[T], V]) -> "Box[V]": ...


class GroupBox(Box[Group]): ...


class Closing(Protocol):
    def close(self) -> Part: ...


class File:
    def close(self) -> Part: ...


class Lazy:
    def __get__(self, of, kind) -> Group: ...


class Holder:
    lazy = Lazy()  #> Lazy
    made = Shape
    table = {"a": Shape(), "b": Shape()}  #> Shape*2

    def __getattr__(self, name) -> Part: ...


def timed(run: Callable[P, T]) -> Callable[P, T]: ...


def twice(run):
    @functools.wraps(run)
    def inner(*args, **kwargs):
        run(*args, **kwargs)
        return run(*args, **kwargs)
    return inner


@timed
def timed_group() -> Group: ...


@twice
def twice_group(): return Group()  #> Group


@contextlib.contextmanager
def opened(name): yield Shape(name)  #> Shape


def same(x: K) -> K: ...
def closing(x: Closing): ...
def either(flag) -> Union[Part, Group]: ...
async def later() -> Group: ...
def gives(): yield Part()  #> Part
def through(x): return x


default = Group()  #> Group
table: Dict[str, Group] = {}
grouped = defaultdict(list)

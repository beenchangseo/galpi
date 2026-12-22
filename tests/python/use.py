import itertools
import shapes
from shapes import *
from shapes import default as standard, table
from elsewhere import Unknown


def members(shape: Shape, group: Group):
    shape.area()  #> Shape.area
    group.area()  #> Group.area
    group.members()  #> Group.members
    group.name.upper()
    group.copy().members()  #> Group.members Shape.copy
    group.first.turn()  #> Part.turn
    shape.last.turn()  #> Part.turn
    group.slow.members()  #> Group.members
    group.parent.area()  #> Shape.area
    shape.parts[0].turn()  #> Part.turn
    shape.kind.label()  #> Kind.label
    Kind.ROUND.label()  #> Kind.label
    Group.build().members()  #> Group.members Shape.build
    Shape.load().members()  #> Group.members Shape.load
    Shape.area(group)  #> Shape.area
    group.pick(1).turn()  #> Part.turn Shape.pick*3
    group.pick("a").members()  #> Group.members Shape.pick*3
    shape[0].turn()  #> Part.turn
    shape().turn()  #> Part.turn
    (shape + group).members()  #> Group.members
    same(group).members()  #> Group.members same
    shape.missing()


def values(record: Record, box: Box[Group], held: Holder):
    record.shape.area()  #> Shape.area
    record.group.members()  #> Group.members
    record.save()  #> Record.save
    dataclasses.replace(record).save()  #> Record.save
    box.get().members()  #> Box.get Group.members
    box.value.members()  #> Group.members
    box.map(lambda one: one.first).get().turn()  #> Box.get Box.map Part.turn
    GroupBox(Group()).get().members()  #> Box.get Group Group.members GroupBox
    Box(Part()).get().turn()  #> Box Box.get Part Part.turn
    held.lazy.members()  #> Group.members
    held.made().area()  #> Shape.area
    held.table["a"].area()  #> Shape.area
    held.other.turn()  #> Part.turn
    closing(File())  #> File closing
    pair = Pair(Shape(), Part())  #> Pair Part Shape
    pair.one.area()  #> Shape.area
    pair[1].turn()  #> Part.turn
    one, two = pair
    two.turn()  #> Part.turn


def flows(flag, thing: Union[Shape, Part, None], many: List[Shape], *rest: Part, **named: Group):
    for shape in many:
        shape.area()  #> Shape.area
    for part in many[0]:
        part.turn()  #> Part.turn
    for at, shape in enumerate(many):
        shape.area()  #> Shape.area
    for name, group in table.items():
        group.members()  #> Group.members
    for group in sorted(table.values(), key=lambda one: one.name):
        group.members()  #> Group.members
    for part in itertools.chain(rest, [Part()]):  #> Part
        part.turn()  #> Part.turn
    [one.area() for one in many if one.pick(1)]  #> Shape.area Shape.pick*3
    rest[0].turn()  #> Part.turn
    named["a"].members()  #> Group.members
    if isinstance(thing, Part):
        thing.turn()  #> Part.turn
        return
    if thing:
        thing.area()  #> Shape.area
    either(flag).turn()  #> Part.turn either
    value = Part() if flag else Group()  #> Group Part
    value.turn()  #> Part.turn
    value.members()  #> Group.members
    value = Shape()  #> Shape
    value.area()  #> Shape.area
    if flag:
        value = Group()  #> Group
    value.members()  #> Group.members
    with Group() as entered:  #> Group
        entered.members()  #> Group.members
    with opened("a") as shape:  #> opened
        shape.area()  #> Shape.area
    while value := through(Part()):  #> Part through
        value.turn()  #> Part.turn
    try:
        last = Group()  #> Group
    except Exception:
        last = Part()  #> Part
    last.turn()  #> Part.turn
    named.get("a", Part()).turn()  #> Part Part.turn
    max(many, key=lambda one: len(one.parts)).area()  #> Shape.area
    next(gives()).turn()  #> Part.turn gives


def functions():
    timed_group().members()  #> Group.members timed_group
    twice_group().members()  #> Group.members twice_group
    make = Group
    make().members()  #> Group.members
    run = Group().members  #> Group
    run()
    default.members()  #> Group.members
    standard.members()  #> Group.members
    shapes.default.members()  #> Group.members
    shapes.Group().members()  #> Group Group.members
    def inner():
        make().area()  #> Group.area
    inner()  #> functions.inner
    (lambda: Part())().turn()  #> Part Part.turn


async def waits():
    (await later()).members()  #> Group.members later
    later().members()  #> later


class Derived(Group):
    def area(self):
        super().area()  #> Group.area
        self.members()  #> Group.members
        self.extra = Part()  #> Part

    def make(self):
        self.extra.turn()  #> Part.turn
        return super().make()  #> Group.make


class Outside(Unknown, Shape):
    def go(self):
        self.go()  #> Outside.go
        self.area()  #> Shape.area


class Before(Shape, Unknown):
    def go(self):
        self.area()  #> Shape.area
        self.nothing()

import pytest
from shapes import Box, Part, Shape


@pytest.fixture
def near(shape):
    return shape.make()  #> Group.make


class Base:
    @pytest.fixture
    def held(self, near):
        self.kept = near
        return Box(near)  #> Box

    @pytest.fixture
    def own(self): return self


class TestShapes(Base):
    @pytest.fixture
    def near(self, near) -> Part: ...

    def test_class(self, near, held, own, brought):
        near.turn()  #> Part.turn
        held.get()  #> Box.get
        own.test_class()  #> TestShapes.test_class
        self.kept.area()  #> Group.area
        brought.close()  #> File.close

    @pytest.mark.parametrize("shape, part", [(1, 2)])
    def test_values(self, shape, part, whole):
        shape.area()
        part.turn()
        whole.members()  #> Group.members

    @pytest.mark.parametrize(["shape"], [3], indirect=True)
    def test_indirect(self, shape):
        shape.members()  #> Group.members

    def helper(self, shape):
        shape.area()

    class TestInner:
        def test_inner(self, near, shape: Shape):
            near.turn()  #> Part.turn
            shape.members()


def test_function(near, part, slow, maker, plain, missing, make_whole):
    near.members()  #> Group.members
    part.area()  #> Shape.area
    slow.turn()  #> Part.turn
    maker().turn()  #> Part.turn
    plain.turn()
    missing.turn()
    make_whole.members()

    def later(): return near.members()  #> Group.members

    def test_nested(part): part.area()


def test_default(shape=None):
    shape.area()


def build(shape):
    shape.area()

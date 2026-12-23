import pytest
from shapes import Group


@pytest.fixture
def shape(shape):
    shape.area()  #> Shape.area
    return Group()  #> Group


@pytest.fixture
def part(part):
    return part.owner()  #> Part.owner

from pytest import fixture as given

import pytest
from fixed import brought
from shapes import Group, Part, Shape


@pytest.fixture
def shape():
    return Shape()  #> Shape


@pytest.fixture(scope="module", name="whole")
def make_whole(shape) -> Group:
    shape.area()  #> Shape.area


@given
def part(whole):
    yield whole[0]


@given()
async def slow():
    return Part()  #> Part


@pytest.fixture
def maker():
    def inner(): return Part()  #> Part
    return inner


def plain(): return Part()  #> Part

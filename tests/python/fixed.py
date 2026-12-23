import pytest
from shapes import File


@pytest.fixture
def brought() -> "Iterator[File]":
    yield File()  #> File

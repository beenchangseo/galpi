from elsewhere import Unknown

from . import mapper as mapperlib
from .tools import tool as mapper
from .tools import Settings


class Loose(Unknown): ...


settings = Settings()  #> Settings
loose = Loose()  #> Loose

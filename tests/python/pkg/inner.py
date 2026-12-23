from . import mapper as mapperlib
from . import settings, loose

mapperlib.registries()  #> registries
mapperlib()  #> tool
settings.read()  #> Settings.read
settings.reload()  #> reload
loose.reload()


def late():
    from . import mapper as here
    here.registries()  #> registries

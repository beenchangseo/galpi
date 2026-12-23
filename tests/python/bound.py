from typing import TYPE_CHECKING
from named import late, other, registry, wrap

RUNNER = None

if TYPE_CHECKING:
    from named import Client as Checked
else:
    Checked = object()

try:
    from named import helper as tried
    from elsewhere import absent
except ImportError:
    tried = None
    absent = None


def imports():
    from named import helper
    given = helper
    given()
    helper()  #> helper


def alias_where_none(self):
    cls = self.kind
    if cls is None:
        from named import Client as cls
    return cls(1)  #> Client


def import_or_definition(flag):
    if flag:
        from named import helper as run
    else:
        def run(): ...
    run()  #> helper import_or_definition.run

    def inner():
        run()  #> helper import_or_definition.run
    inner()  #> import_or_definition.inner


def import_or_parameter(flag, other):
    if flag:
        from named import helper as other
    other()  #> helper


def definition_or_value(flag, call):
    run = call
    if flag:
        def run(): ...
    run()  #> definition_or_value.run
    run = wrap(run)  #> wrap
    run()  #> definition_or_value.run


def definitions(flag):
    later = lambda: Later()  #> definitions.Later
    if flag:
        class Later: ...
    else:
        class Later: ...
    return later


def what_another_name_holds(flag):
    from named import helper
    if flag:
        def given(): ...
    else:
        given = helper
    given()  #> what_another_name_holds.given


def one_after_the_other():
    from named import helper as go
    go()  #> helper
    from named import other as go
    go()  #> other


def checked():
    Checked()  #> Client
    if tried is not None:
        tried()  #> helper
    if callable(late):
        late()  #> late
    absent()  #> absent


def get():
    global RUNNER
    if RUNNER is None:
        RUNNER = wrap(None)  #> wrap
    return RUNNER(1)  #> RUNNER


def prepare():
    global Made
    Made = None


def build():
    global Made
    class Made: ...


def used():
    Made()  #> build.Made


class Base:
    registry = registry()  #> registry
    steps = [tried(), *other()]  #> helper other

    @wrap(late())  #> late wrap
    def late(self): ...


def lists():
    return [*other()], {*other()}, [*registry().rows()]  #> other*2 registry

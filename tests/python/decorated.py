class register:
    def __init__(self):
        self.fns = {}

    @classmethod
    def init(cls, fn):
        return register().for_db("*")(fn)  #> register register.for_db

    def for_db(self, *names):
        def decorate(fn):
            self.fns[names] = fn
            return self
        return decorate


@register.init
def setup(url): ...


def plain(): ...

class Meta(type):
    def __new__(mcs, name, bases, attrs, **kwargs):
        super_new = super().__new__
        if not bases:
            return super_new(mcs, name, bases, attrs)
        made = super_new(mcs, name, bases, attrs, **kwargs)
        made.register()  #> Meta.register
        other = super().__new__(mcs, name, bases, attrs)
        other.register()  #> Meta.register
        third = type.__new__(mcs, name, bases, attrs)
        third.register()  #> Meta.register
        fourth = super(Meta, mcs).__new__(mcs, name, bases, attrs)
        fourth.register()  #> Meta.register
        return made

    def register(cls): ...


class Plain(type):
    def mark(cls): ...


class Base(metaclass=Meta):
    def run(self): ...

    @classmethod
    def build(cls):
        return cls()


class Quiet(metaclass=Plain):
    def run(self): ...


class Mixin:
    def mix(self): ...


def make(form=Base):
    return type(form)("X", (form,), {})


def make_quiet(form=Quiet):
    return type(form)("X", (form,), {})


def use(some, form: type[Base]):
    make()().run()  #> Base.run make
    make().register()  #> Meta.register make
    make_quiet()().run()  #> Quiet.run make_quiet
    make_quiet().mark()  #> Plain.mark make_quiet
    Meta("Y", (Base,), {})().run()  #> Base.run Meta
    Meta("Y", (Base,), {}).register()  #> Meta Meta.register
    Plain("Y", (Quiet,), {})().run()  #> Plain Quiet.run
    Plain("Y", (Quiet,), {}).mark()  #> Plain Plain.mark
    type("Z", (Base,), {})().run()  #> Base.run
    type("Z", (Base,), {}).register()  #> Meta.register
    type("Z", (Base, Quiet), {})().run()  #> Base.run
    kinds = (Quiet, Base)
    type("Z", kinds, {})().run()  #> Quiet.run
    type("Z", (Mixin, Base), {})().run()  #> Base.run
    type("Z", (Mixin, Base), {})().mix()  #> Mixin.mix
    X = type("X", (Mixin,), {"a": 1})
    X().mix()  #> Mixin.mix
    X.mix(X())  #> Mixin.mix
    type("Z", (some, Base), {})().run()  #> Base.run
    type("Z", (Mixin, some), {})().run()
    type("Z", (Mixin, some), {})().mix()  #> Mixin.mix
    type("Z", (form,), {})().run()  #> Base.run
    type(form)("Z", (form,), {})().run()  #> Base.run
    type(some)("Z", (form,), {})().run()
    type("Z", (Mixin,), {}, other=1)().mix()  #> Mixin.mix
    type("Z", bases=(Mixin,), dict={})().mix()  #> Mixin.mix


class A:
    def go(self): ...


class M:
    def go(self): ...
    def stop(self): ...


class B(M, A):
    def one(self):
        super(M, self).go()  #> A.go
        super(B, self).go()  #> M.go
        super(M, self).stop()

    @classmethod
    def two(cls):
        super(M, cls).go(cls())  #> A.go
        super(B, cls).go(cls())  #> M.go


class C(B):
    def one(self):
        super(B, self).go()  #> M.go
        super(M, self).go()  #> A.go
        super(C, self).one()  #> B.one


def outside(b: B):
    super(M, b).go()  #> A.go
    super(B, b).go()  #> M.go
    super(M, B).go(b)  #> A.go

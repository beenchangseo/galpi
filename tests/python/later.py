import shapes

helper = None
box = None
Base = None
Other = None
call = None


class Tests:
    def setup(self):
        global helper, box, fresh, Base, Other, call
        from named import helper
        from named import helper as fresh
        import shapes as box

        class Base(shapes.Shape):
            def own(self): ...

        class Other(shapes.Shape): ...

        def call():
            return shapes.Shape()  #> Shape

    def again(self):
        global Other
        Other = 1

    def test(self):
        helper()  #> helper
        fresh()  #> helper
        box.table()  #> table

        class Mine(Base):
            def go(self):
                self.own()  #> Base.own
                self.area()  #> Shape.area

        Mine().area()  #> Shape.area test.Mine
        Base().own()  #> Base.own setup.Base

        class More(Other): ...

        More().area()  #> Shape.area test.More
        call().area()  #> Shape.area setup.call

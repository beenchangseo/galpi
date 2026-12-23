import exports
from exports import one, two, three, nine, twelve


def far():
    one.a()
    one.b()  #> B.b
    two.a()  #> A.a
    three.b()
    nine.a()  #> A.a
    twelve.b()  #> B.b
    exports.one.b()  #> B.b
    exports.nine.a()  #> A.a
    exports.two.a()  #> A.a
    exports.assert_never(one)
    exports.only_old()  #> only_old

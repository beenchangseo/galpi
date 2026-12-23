from itself import second as other
from itself import *
import itself


def use():
    other()  #> helper
    second()  #> helper
    itself.second()  #> helper


def renamed():
    from itself import second as own
    own()  #> helper

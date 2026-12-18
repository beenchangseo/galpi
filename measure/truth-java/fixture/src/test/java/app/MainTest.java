package app;

import static lib.Asserts.*;
import static lib.Checks.show;
import static shape.Kind.of;
import static shape.Shapes.*;

import lib.Gadget;
import shape.Square;
import shape.Version;

public class MainTest {
    private Gadget gadget;

    void uses(Square square, Report report) {
        gadget.spin();
        missing();
        show(square);
        total(square, square);
        of("s");
        report.add(square).add(gadget.label());
        new Report(gadget.label());
        new Square(gadget.count());
        Version.text();
        Widget widget = new Widget();
        widget.size();
    }
}

class Widget extends Gadget {
    int size() {
        return count();
    }
}

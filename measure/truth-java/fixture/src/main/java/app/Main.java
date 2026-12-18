package app;

import static shape.Kind.of;
import static shape.Shapes.*;

import java.util.List;
import shape.*;
import shape.Shapes.Counter;

public class Main {
    private final Shapes.Namer namer = NAMER;
    private int runs;

    public static void main(String[] args) {
        Main main = new Main();
        main.run(new Square(2), Circle.UNIT);
    }

    void run(Square square, Shape other) {
        runs++;
        helper();
        this.helper();
        Report report = new Report("run");
        report.add(square);
        report.add(other.name());
        Report.banner();
        String both = show(square) + show("%s", other) + show((Object) other);
        Square big = Square.sum(square, square.grow(1), square.grow(2.0));
        List<Shape> list = Shapes.<Shape>listOf(big);
        Kind kind = of("r");
        Counter counter = new Counter();
        Counter.Step step = counter.new Step();
        step.next();
        new shape.Shapes.Counter();
        namer.nameOf(other);
        Shape anonymous = new Shape() {
            @Override
            public double area() {
                return total(square, other);
            }

            @Override
            public String name() {
                return describe();
            }
        };
        Runnable later = () -> report.add(anonymous);
        later.run();
        String text = report
            .add(big)
            .
            toString();
        System.out.println(text + both + list + kind + Base.unit() + big.name() + Version.text());
    }

    private void helper() {}
}

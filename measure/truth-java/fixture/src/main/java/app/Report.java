package app;

import java.util.ArrayList;
import java.util.List;
import shape.Shape;
import shape.Square;

/** Report. */
public class Report {
    private final List<String> lines = new ArrayList<>();
    private final String title;

    public Report(String title) {
        this.title = title;
    }

    public Report() {
        this("untitled");
    }

    public Report add(Shape shape) {
        return add(shape.describe());
    }

    public Report add(String line) {
        lines.add(line);
        return this;
    }

    public static void banner() {
        System.out.println(new Report().title);
    }

    @Override
    @SuppressWarnings("unused")
    public
    String
    toString() {
        Square unit = new Square(1) {
            @Override
            public String name() {
                return "unit";
            }
        };
        return title + lines + unit.name();
    }
}

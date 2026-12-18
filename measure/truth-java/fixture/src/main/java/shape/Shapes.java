package shape;

import java.util.ArrayList;
import java.util.List;
import java.util.function.Function;

public final class Shapes {
    private Shapes() {}

    public static double total(Shape first, Shape second) {
        return first.area() + second.area();
    }

    public static String show(Object value) {
        return "object";
    }

    public static String show(Shape value) {
        return value.describe();
    }

    public static String show(String format, Object... values) {
        return String.format(format, values);
    }

    public static <T> List<T> listOf(T one) {
        List<T> list = new ArrayList<>();
        list.add(one);
        return list;
    }

    public static class Counter {
        int count;

        public class Step {
            public int next() {
                return bump();
            }
        }

        int bump() {
            return ++count;
        }
    }

    public interface Namer {
        String nameOf(Shape shape);
    }

    public static final Namer NAMER = shape -> shape.name();

    public static final Function<Shape, String> SHOW = Shapes::show;
}

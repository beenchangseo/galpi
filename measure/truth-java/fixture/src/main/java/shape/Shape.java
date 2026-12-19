package shape;

/** Shape. */
public interface Shape {
    double area();

    default String describe() {
        return name() + " " + area();
    }

    String name();
}

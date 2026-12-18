package shape;

/** 도형. */
public interface Shape {
    double area();

    default String describe() {
        return name() + " " + area();
    }

    String name();
}

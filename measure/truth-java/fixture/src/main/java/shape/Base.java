package shape;

public abstract class Base implements Shape {
    protected final String label;

    protected Base(String label) {
        this.label = label;
    }

    protected Base() {
        this("base");
    }

    @Override
    public String name() {
        return label;
    }

    public String describe() {
        return "[" + Shape.super.describe() + "]";
    }

    public static Base unit() {
        return new Square(1);
    }
}

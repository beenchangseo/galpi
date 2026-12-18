package shape;

public record Circle(double radius) implements Shape {
    public static final Circle UNIT = new Circle(1);

    @Override
    public double area() {
        return Math.PI * radius() * radius;
    }

    @Override
    public String name() {
        return "circle";
    }
}

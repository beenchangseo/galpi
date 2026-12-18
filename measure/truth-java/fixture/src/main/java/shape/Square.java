package shape;

public class Square extends Base {
    final double side;

    public Square(double side) {
        super("square");
        this.side = side;
    }

    public Square(Square other) {
        this(other.side);
    }

    @Override
    public double area() {
        return side * side;
    }

    @Override
    public String describe() {
        return super.describe() + "!";
    }

    public Square grow(double by) {
        return new Square(side + by);
    }

    public Square grow(int times) {
        return this.grow((double) times * side);
    }

    public static Square sum(Square... all) {
        double total = 0;
        for (Square one : all) total += one.side;
        return new Square(total);
    }
}

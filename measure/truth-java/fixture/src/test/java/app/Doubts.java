package app;

import lib.Gadget;
import shape.Shapes;

class Doubts {
    void take(Gadget gadget) {}

    void take(String text) {}

    void only(Gadget gadget) {}

    Report pick(Gadget gadget) {
        return new Report();
    }

    String pick(String text) {
        return text;
    }

    void run(Report report, Widget widget, Gadget gadget) {
        take("x");
        only(gadget);
        Shapes.show(widget);
        Shapes.show(report);
        report.add(gadget.label())
            .toString();
        pick("x").toString();
        (pick("y")).length();
    }

    Report kept;

    class Inner extends Gadget {
        void go() {
            kept.toString();
        }
    }

    Report[] many;

    Doubts same(Gadget gadget) {
        return this;
    }

    Doubts same(String text) {
        return this;
    }

    void each(Gadget gadget, java.util.function.Consumer<Report> body) {}

    void each(String text, java.util.function.Consumer<Report> body) {}

    void infer(java.util.List<Report> reports) {
        var chosen = same("q");
        chosen.infer(reports);
        var plain = new Report();
        plain.toString();
        for (var one : reports) one.toString();
        reports.forEach(item -> item.toString());
        each("s", item -> item.toString());
        same("q").kept.toString();
        this.kept.toString();
        many[0].toString();
    }

    static class Parent {
        void mix(Gadget gadget) {}
    }

    static class Child extends Parent {
        void mix(String text) {}

        void go() {
            mix("m");
        }
    }
}

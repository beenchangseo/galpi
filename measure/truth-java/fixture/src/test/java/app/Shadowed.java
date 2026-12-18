package app;

import lib.Report;

class Shadowed {
    void run() {
        Report report = new Report("t");
        report.add("line");
        Main.main(null);
    }
}

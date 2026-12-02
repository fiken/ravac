package demo;

public class Worker {
    private int base;

    public Worker(int base) {
        this.base = base;
    }

    public int compute(int n) {
        int result = this.base;
        if (n > 0) {
            result = Main.twice(result + n);
        } else {
            result = result - 1;
        }
        return result;
    }
}

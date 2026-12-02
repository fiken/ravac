package demo;

public class Main {
    public static void main(String[] args) {
        Worker worker = new Worker(6);
        System.out.println(worker.compute(3));
        System.out.println(worker.compute(0));
    }

    static int twice(int value) {
        return value * 2;
    }
}

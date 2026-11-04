import dev.mcs.bridge.common.SnapshotBudget;
import java.util.Collections;
import java.util.Iterator;

/** Validates bounded work even with an unending entity iterator, without a Minecraft server. */
public final class SnapshotBudgetProbe {
    private static final class Infinite implements Iterator<Object> {
        int visited;
        public boolean hasNext() { return true; }
        public Object next() { visited++; return this; }
    }
    public static void main(String[] args) {
        SnapshotBudget budget = new SnapshotBudget(10000);
        if (!Integer.valueOf(3).equals(budget.count(Collections.nCopies(3, "entity").iterator()))) throw new AssertionError();
        Infinite infinite = new Infinite();
        if (budget.count(infinite) != null || infinite.visited != 9997 || budget.remaining() != 0) throw new AssertionError("Unbounded/estimated count");
        Infinite nextDimension = new Infinite();
        if (budget.count(nextDimension) != null || nextDimension.visited != 0) throw new AssertionError("Budget was not global");
        if (!Integer.valueOf(0).equals(budget.count(Collections.emptyIterator()))) throw new AssertionError("Known empty dimension lost");
        SnapshotBudget exact = new SnapshotBudget(2);
        if (!Integer.valueOf(2).equals(exact.count(Collections.nCopies(2, "entity").iterator()))) throw new AssertionError("Exact boundary must remain exact");
        System.out.println("PASS: global 10000-entity budget, null on truncation, zero remaining work, exact/empty counts");
    }
}

package dev.mcs.bridge.common;

import java.util.Iterator;

/** A shared per-snapshot traversal budget. Null means the total is unknown, never estimated. */
public final class SnapshotBudget {
    private int remaining;
    public SnapshotBudget(int maximum) {
        if (maximum < 0) throw new IllegalArgumentException("Negative traversal budget");
        remaining = maximum;
    }
    public Integer count(Iterator<?> entities) {
        int count = 0;
        while (remaining > 0 && entities.hasNext()) {
            entities.next(); count++; remaining--;
        }
        return entities.hasNext() ? null : count;
    }
    public int remaining() { return remaining; }
}

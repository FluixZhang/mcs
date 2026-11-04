import com.google.gson.JsonObject;
import dev.mcs.bridge.common.IpcClient;

/** Isolated transport probe: one nearly-1-MiB frame exceeds normal UDS send buffers. */
public final class TransportProbe {
    public static void main(String[] args) throws Exception {
        JsonObject hello = new JsonObject();
        hello.addProperty("type", "hello"); hello.addProperty("protocol", 1);
        hello.addProperty("run_id", "transport-probe");
        JsonObject snapshot = new JsonObject();
        snapshot.addProperty("type", "telemetry");
        snapshot.addProperty("padding", "x".repeat(IpcClient.MAX_FRAME - 128));
        try (IpcClient client = new IpcClient(args[0], hello, (session, request) -> {}, () -> snapshot)) {
            client.start(); Thread.sleep(20000);
        }
    }
}

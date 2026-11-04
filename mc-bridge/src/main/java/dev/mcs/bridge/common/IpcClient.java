package dev.mcs.bridge.common;

import com.google.gson.*;
import java.io.ByteArrayOutputStream;
import java.io.IOException;
import java.net.StandardProtocolFamily;
import java.net.UnixDomainSocketAddress;
import java.nio.ByteBuffer;
import java.nio.channels.SelectionKey;
import java.nio.channels.Selector;
import java.nio.channels.SocketChannel;
import java.nio.charset.CodingErrorAction;
import java.nio.charset.StandardCharsets;
import java.util.concurrent.ArrayBlockingQueue;
import java.util.function.BiConsumer;
import java.util.function.Supplier;

/** Loader-independent, bounded JSON-lines client. All socket work is confined to a daemon. */
public final class IpcClient implements AutoCloseable {
    public static final int MAX_FRAME = 1024 * 1024;
    private static final Gson JSON = new GsonBuilder().serializeNulls().create();
    private final String path;
    private final JsonObject hello;
    private final BiConsumer<Session, JsonObject> handler;
    private final Supplier<JsonObject> telemetry;
    private volatile boolean running = true;
    private volatile Session current;
    private volatile long telemetryIntervalNanos = 3_000_000_000L;
    private volatile Selector selector;
    private final Thread thread;

    public final class Session {
        private final ArrayBlockingQueue<ByteBuffer> outgoing = new ArrayBlockingQueue<>(32);
        private volatile boolean negotiated;
        private volatile boolean valid = true;
        public boolean active() { return running && valid && negotiated && current == this; }
        public void send(JsonObject message) {
            if (!active()) return;
            try {
                if (!outgoing.offer(encode(message))) invalidate();
                Selector s = selector;
                if (s != null) s.wakeup();
            } catch (IOException e) { invalidate(); }
        }
        private void invalidate() {
            valid = false;
            Selector s = selector;
            if (s != null) s.wakeup();
        }
    }

    public IpcClient(String path, JsonObject hello, BiConsumer<Session, JsonObject> handler,
                     Supplier<JsonObject> telemetry) {
        this.path = path; this.hello = hello; this.handler = handler; this.telemetry = telemetry;
        thread = new Thread(this::run, "mcs-bridge-ipc");
        thread.setDaemon(true);
    }
    public void start() { thread.start(); }
    public long telemetryIntervalNanos() { return telemetryIntervalNanos; }

    private void run() {
        long backoff = 250;
        while (running) {
            long started = System.nanoTime();
            try { connect(); } catch (Exception ignored) {
                // Never log commands. Backend may be absent during startup.
            } finally {
                Session s = current;
                if (s != null) s.invalidate();
                current = null; selector = null;
            }
            if (!running) break;
            if (System.nanoTime() - started > 30_000_000_000L) backoff = 250;
            try { Thread.sleep(backoff); } catch (InterruptedException ignored) { }
            backoff = Math.min(10_000, backoff * 2);
        }
    }

    private void connect() throws IOException {
        Session session = new Session();
        current = session;
        try (Selector sel = Selector.open(); SocketChannel channel = SocketChannel.open(StandardProtocolFamily.UNIX)) {
            selector = sel;
            channel.configureBlocking(false);
            channel.connect(UnixDomainSocketAddress.of(path));
            channel.register(sel, SelectionKey.OP_CONNECT);
            long deadline = System.nanoTime() + 10_000_000_000L;
            while (!channel.finishConnect()) {
                if (!running || System.nanoTime() > deadline) throw new IOException("connect timeout");
                sel.select(100);
                sel.selectedKeys().clear();
            }
            session.outgoing.add(encode(hello));
            ByteBuffer input = ByteBuffer.allocate(16384);
            ByteArrayOutputStream frame = new ByteArrayOutputStream();
            ByteBuffer output = null;
            long nextTelemetry = 0;
            long frameDeadline = 0, writeDeadline = 0;
            SelectionKey key = channel.keyFor(sel);
            while (running && session.valid) {
                long now = System.nanoTime();
                if (!session.negotiated && now > deadline) throw new IOException("hello timeout");
                if (frameDeadline != 0 && now > frameDeadline) throw new IOException("partial frame timeout");
                if (output != null && now > writeDeadline) throw new IOException("write timeout");
                if (session.negotiated && now >= nextTelemetry) {
                    JsonObject snapshot = telemetry.get();
                    if (snapshot != null) session.send(snapshot);
                    nextTelemetry = now + telemetryIntervalNanos;
                }
                if (output == null) {
                    output = session.outgoing.poll();
                    if (output != null) writeDeadline = now + 5_000_000_000L;
                }
                key.interestOps(SelectionKey.OP_READ | (output == null ? 0 : SelectionKey.OP_WRITE));
                sel.select(100);
                sel.selectedKeys().clear();
                if (output != null) {
                    channel.write(output);
                    if (!output.hasRemaining()) output = null;
                }
                int n = channel.read(input);
                if (n < 0) throw new IOException("EOF");
                input.flip();
                while (input.hasRemaining()) {
                    byte b = input.get();
                    if (b == '\n') {
                        String line = StandardCharsets.UTF_8.newDecoder()
                            .onMalformedInput(CodingErrorAction.REPORT).decode(ByteBuffer.wrap(frame.toByteArray())).toString();
                        frame.reset();
                        frameDeadline = 0;
                        JsonObject message;
                        try { message = JsonParser.parseString(line).getAsJsonObject(); }
                        catch (RuntimeException e) { throw new IOException("invalid JSON", e); }
                        if (!session.negotiated) {
                            if (!"hello_ack".equals(string(message, "type")) ||
                                !message.has("protocol") || !message.get("protocol").isJsonPrimitive() ||
                                !message.get("protocol").getAsJsonPrimitive().isNumber() ||
                                !"1".equals(message.get("protocol").getAsString()) ||
                                !message.has("run_id") || !message.get("run_id").isJsonPrimitive() ||
                                !message.get("run_id").getAsJsonPrimitive().isString() ||
                                !hello.get("run_id").getAsString().equals(message.get("run_id").getAsString()) ||
                                (message.has("success") && !message.get("success").getAsBoolean()))
                                throw new IOException("hello negotiation rejected");
                            long intervalMs = 3000;
                            if (message.has("telemetry_interval_ms")) {
                                JsonElement interval = message.get("telemetry_interval_ms");
                                if (!interval.isJsonPrimitive() || !interval.getAsJsonPrimitive().isNumber() ||
                                    !interval.getAsString().matches("[0-9]{1,5}"))
                                    throw new IOException("invalid telemetry interval");
                                intervalMs = interval.getAsLong();
                                if (intervalMs < 100 || intervalMs > 60000) throw new IOException("unsupported telemetry interval");
                            }
                            telemetryIntervalNanos = intervalMs * 1_000_000L;
                            session.negotiated = true;
                        } else handler.accept(session, message);
                    } else {
                        if (frame.size() >= MAX_FRAME) throw new IOException("frame exceeds 1 MiB");
                        if (frame.size() == 0) frameDeadline = System.nanoTime() + 10_000_000_000L;
                        frame.write(b);
                    }
                }
                input.clear();
            }
        }
    }
    public static String string(JsonObject o, String key) { return o.has(key) ? o.get(key).getAsString() : ""; }
    private static ByteBuffer encode(JsonObject object) throws IOException {
        byte[] bytes = JSON.toJson(object).getBytes(StandardCharsets.UTF_8);
        if (bytes.length > MAX_FRAME) throw new IOException("frame exceeds 1 MiB");
        ByteBuffer result = ByteBuffer.allocate(bytes.length + 1);
        result.put(bytes).put((byte)'\n').flip();
        return result;
    }
    @Override public void close() {
        running = false;
        Session s = current;
        if (s != null) s.invalidate();
        thread.interrupt();
    }
}

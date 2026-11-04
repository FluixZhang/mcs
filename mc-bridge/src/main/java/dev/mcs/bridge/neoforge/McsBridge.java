package dev.mcs.bridge.neoforge;

import com.google.gson.*;
import dev.mcs.bridge.common.IpcClient;
import dev.mcs.bridge.common.SnapshotBudget;
import net.minecraft.commands.CommandSource;
import net.minecraft.commands.CommandSourceStack;
import net.minecraft.network.chat.Component;
import net.minecraft.server.MinecraftServer;
import net.minecraft.server.level.ServerLevel;
import net.minecraft.server.level.ServerPlayer;
import net.neoforged.bus.api.SubscribeEvent;
import net.neoforged.fml.ModList;
import net.neoforged.fml.common.Mod;
import net.neoforged.neoforge.common.NeoForge;
import net.neoforged.neoforge.event.TickEvent;
import net.neoforged.neoforge.event.server.ServerStartedEvent;
import net.neoforged.neoforge.event.server.ServerStoppingEvent;
import org.slf4j.Logger;
import com.mojang.logging.LogUtils;

import java.util.ArrayDeque;
import java.util.ArrayList;
import java.util.List;
import java.util.concurrent.atomic.AtomicInteger;

@Mod("mcs_bridge")
public final class McsBridge {
    private static final Logger LOG = LogUtils.getLogger();
    private IpcClient client;
    private volatile JsonObject snapshot;
    private final AtomicInteger pending = new AtomicInteger();
    private final AtomicInteger completions = new AtomicInteger();
    private final ArrayDeque<Sample> ticks = new ArrayDeque<>();
    private long tickStart, lastSnapshot;
    private record Sample(long ended, long duration) {}

    public McsBridge() { NeoForge.EVENT_BUS.register(this); }

    @SubscribeEvent public void started(ServerStartedEvent event) {
        String socket = System.getenv("MCS_BRIDGE_SOCKET");
        String run = System.getenv("MCS_BRIDGE_RUN_ID");
        if (socket == null || socket.isBlank() || run == null || run.isBlank()) {
            LOG.warn("MCS bridge disabled: MCS_BRIDGE_SOCKET and MCS_BRIDGE_RUN_ID are required");
            return;
        }
        JsonObject hello = new JsonObject();
        hello.addProperty("type", "hello"); hello.addProperty("protocol", 1);
        hello.addProperty("run_id", run);
        hello.addProperty("mc_version", "1.20.4"); hello.addProperty("loader", "neoforge");
        hello.addProperty("loader_version", ModList.get().getModContainerById("neoforge").orElseThrow().getModInfo().getVersion().toString());
        hello.addProperty("bridge_version", ModList.get().getModContainerById("mcs_bridge").orElseThrow().getModInfo().getVersion().toString());
        JsonArray caps = new JsonArray();
        for (String cap : List.of("telemetry", "tick_metrics", "players", "dimensions", "command", "complete")) caps.add(cap);
        hello.add("capabilities", caps);
        MinecraftServer server = event.getServer();
        client = new IpcClient(socket, hello, (session, request) -> request(server, session, request), () -> snapshot);
        client.start();
        LOG.info("MCS bridge enabled (protocol 1, NeoForge 20.4.237)");
    }

    private void request(MinecraftServer server, IpcClient.Session session, JsonObject request) {
        String type = IpcClient.string(request, "type");
        if (!request.has("id") || (!type.equals("command") && !type.equals("complete"))) return;
        if (pending.incrementAndGet() > 64) {
            pending.decrementAndGet();
            session.send(error(request, type, "Bridge busy: at most 64 requests in flight"));
            return;
        }
        server.execute(() -> {
            if (!session.active()) { pending.decrementAndGet(); return; }
            try {
                if (type.equals("command")) command(server, session, request);
                else complete(server, session, request);
            } catch (Exception e) {
                session.send(error(request, type, e.getMessage() == null ? e.getClass().getSimpleName() : e.getMessage()));
            } finally { pending.decrementAndGet(); }
        });
    }
    private static JsonObject response(JsonObject request, String type) {
        JsonObject result = new JsonObject(); result.add("id", request.get("id")); result.addProperty("type", type); return result;
    }
    private static JsonObject error(JsonObject request, String type, String message) {
        JsonObject result = response(request, type.equals("command") ? "command_result" : "complete_result");
        result.addProperty("success", false); result.addProperty("error", message);
        JsonArray output = new JsonArray();
        if (type.equals("command")) output.add(message);
        result.add(type.equals("command") ? "output" : "suggestions", output);
        return result;
    }
    private static String canonical(JsonObject request, String field) {
        if (!request.has(field) || !request.get(field).isJsonPrimitive() || !request.get(field).getAsJsonPrimitive().isString())
            throw new IllegalArgumentException(field + " must be a string");
        String text = request.get(field).getAsString();
        if (text.startsWith("/") || text.indexOf('\n') >= 0 || text.indexOf('\r') >= 0 || text.indexOf('\0') >= 0 || text.length() > 32767)
            throw new IllegalArgumentException("Canonical input must have no leading slash, CR/LF or NUL and at most 32767 UTF-16 units");
        return text;
    }
    private static CommandSourceStack source(MinecraftServer server, Capture capture) {
        return server.createCommandSourceStack().withSource(capture).withCallback((success, value) -> {
            capture.callbackReceived = true;
            capture.success |= success;
            capture.result = value;
        });
    }
    private void command(MinecraftServer server, IpcClient.Session session, JsonObject request) {
        String command = canonical(request, "command");
        Capture capture = new Capture();
        JsonObject result = response(request, "command_result");
        try {
            // Use Minecraft's execution context, not bare Brigadier execute: this also supports
            // function/execute/return commands and NeoForge command execution hooks.
            server.getCommands().performPrefixedCommand(source(server, capture), command);
        } catch (Exception e) {
            capture.sendSystemMessage(Component.literal("Command exception: " + e.getClass().getSimpleName()));
            capture.success = false;
        }
        result.addProperty("success", capture.callbackReceived && capture.success);
        result.addProperty("result", capture.result);
        result.addProperty("callback_received", capture.callbackReceived);
        JsonArray output = new JsonArray();
        synchronized (capture) { capture.lines.forEach(output::add); }
        result.add("output", output); result.addProperty("output_truncated", capture.truncated);
        session.send(result);
    }
    private void complete(MinecraftServer server, IpcClient.Session session, JsonObject request) {
        String buffer = canonical(request, "buffer");
        if (!request.has("cursor") || !request.get("cursor").isJsonPrimitive() ||
            !request.get("cursor").getAsJsonPrimitive().isNumber() ||
            !request.get("cursor").getAsString().matches("[0-9]{1,5}"))
            throw new IllegalArgumentException("cursor must be a nonnegative UTF-16 integer offset");
        int cursor = request.get("cursor").getAsInt();
        if (cursor < 0 || cursor > buffer.length() ||
            (cursor > 0 && cursor < buffer.length() && Character.isHighSurrogate(buffer.charAt(cursor - 1)) && Character.isLowSurrogate(buffer.charAt(cursor))))
            throw new IllegalArgumentException("cursor must be a UTF-16 boundary within buffer");
        var dispatcher = server.getCommands().getDispatcher();
        var parsed = dispatcher.parse(buffer, source(server, new Capture()));
        // Vanilla and mod suggestion providers may return incomplete futures. Never join/get on the tick thread.
        if (completions.incrementAndGet() > 64) {
            completions.decrementAndGet();
            session.send(error(request, "complete", "Too many pending suggestion providers"));
            return;
        }
        java.util.concurrent.CompletableFuture<com.mojang.brigadier.suggestion.Suggestions> future;
        try { future = dispatcher.getCompletionSuggestions(parsed, cursor); }
        catch (RuntimeException e) { completions.decrementAndGet(); throw e; }
        future.orTimeout(10, java.util.concurrent.TimeUnit.SECONDS).whenComplete((suggestions, failure) -> {
            completions.decrementAndGet();
            if (!session.active()) return;
            if (failure != null) { session.send(error(request, "complete", "Suggestion provider failed")); return; }
            JsonObject result = response(request, "complete_result");
            result.addProperty("success", true); result.addProperty("buffer", buffer); result.addProperty("cursor", cursor);
            JsonArray entries = new JsonArray();
            int count = 0;
            for (var suggestion : suggestions.getList()) {
                if (count++ >= 512) break;
                JsonObject entry = new JsonObject();
                entry.addProperty("text", suggestion.getText());
                entry.addProperty("start", suggestion.getRange().getStart());
                entry.addProperty("end", suggestion.getRange().getEnd());
                if (suggestion.getTooltip() == null) entry.add("tooltip", JsonNull.INSTANCE);
                else entry.addProperty("tooltip", suggestion.getTooltip().getString());
                entries.add(entry);
            }
            result.add("suggestions", entries); result.addProperty("truncated", suggestions.getList().size() > 512);
            session.send(result);
        });
    }
    private static final class Capture implements CommandSource {
        final List<String> lines = new ArrayList<>();
        int size;
        boolean truncated, callbackReceived, success;
        int result;
        @Override public synchronized void sendSystemMessage(Component message) {
            String text = message.getString();
            if (lines.size() >= 256 || size + text.length() > 65536) { truncated = true; return; }
            lines.add(text); size += text.length();
        }
        @Override public boolean acceptsSuccess() { return true; }
        @Override public boolean acceptsFailure() { return true; }
        @Override public boolean shouldInformAdmins() { return false; }
    }

    @SubscribeEvent public void tick(TickEvent.ServerTickEvent event) {
        long now = System.nanoTime();
        if (event.phase == TickEvent.Phase.START) { tickStart = now; return; }
        if (tickStart == 0) return;
        ticks.addLast(new Sample(now, now - tickStart));
        while (!ticks.isEmpty() && ticks.peekFirst().ended < now - 60_000_000_000L) ticks.removeFirst();
        if (client == null || now - lastSnapshot < client.telemetryIntervalNanos()) return;
        lastSnapshot = now;
        snapshot = snapshot(event.getServer(), now);
    }
    private JsonObject snapshot(MinecraftServer server, long now) {
        JsonObject result = new JsonObject(); result.addProperty("type", "telemetry");
        result.addProperty("timestamp", System.currentTimeMillis());
        double elapsed = ticks.size() < 2 ? 0 : (ticks.peekLast().ended - ticks.peekFirst().ended) / 1_000_000_000.0;
        double mspt = ticks.stream().mapToLong(Sample::duration).average().orElse(0) / 1_000_000.0;
        if (elapsed <= 0 || ticks.size() < 2) result.add("tps", JsonNull.INSTANCE);
        else result.addProperty("tps", Math.min(20, (ticks.size() - 1) / elapsed));
        result.addProperty("mspt", mspt); result.addProperty("sample_ticks", ticks.size());
        result.addProperty("sample_seconds", elapsed);
        JsonArray players = new JsonArray();
        var online = server.getPlayerList().getPlayers();
        for (int i = 0; i < Math.min(256, online.size()); i++) {
            ServerPlayer player = online.get(i);
            JsonObject p = new JsonObject(); p.addProperty("uuid", player.getUUID().toString());
            p.addProperty("name", player.getGameProfile().getName()); p.addProperty("ping", player.connection.latency());
            p.addProperty("dimension", player.serverLevel().dimension().location().toString());
            p.addProperty("x", player.getX()); p.addProperty("y", player.getY()); p.addProperty("z", player.getZ()); players.add(p);
        }
        result.add("players", players); result.addProperty("online_players", online.size());
        result.addProperty("players_truncated", online.size() > players.size());
        JsonArray dimensions = new JsonArray();
        SnapshotBudget entityBudget = new SnapshotBudget(10000);
        boolean entityScanTruncated = false;
        var levels = server.getAllLevels().iterator();
        while (dimensions.size() < 256 && levels.hasNext()) {
            ServerLevel level = levels.next();
            JsonObject d = new JsonObject(); d.addProperty("id", level.dimension().location().toString());
            d.addProperty("loaded_chunks", level.getChunkSource().getLoadedChunksCount());
            Integer entities = entityBudget.count(level.getAllEntities().iterator());
            if (entities == null) d.add("entities", JsonNull.INSTANCE);
            else d.addProperty("entities", entities);
            d.addProperty("entities_truncated", entities == null);
            entityScanTruncated |= entities == null;
            d.addProperty("players", level.players().size()); dimensions.add(d);
        }
        result.add("dimensions", dimensions);
        result.addProperty("dimensions_truncated", levels.hasNext());
        result.addProperty("entity_scan_truncated", entityScanTruncated);
        return result;
    }
    @SubscribeEvent public void stopping(ServerStoppingEvent event) {
        if (client != null) client.close();
        client = null; snapshot = null; ticks.clear();
    }
}

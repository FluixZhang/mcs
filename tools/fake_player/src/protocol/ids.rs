//! Wire packet IDs, indexed by protocol minus 763. -1 means not registered.
//! 763–774: minecraft-data PC protocol.json; 775–777: Mojang GameProtocols
//! and ConfigurationProtocols packet registrations in the release server jars.

pub(super) const CB_POSITION: [i32; 15] =
    [60, 62, 62, 64, 64, 66, 66, 65, 65, 65, 70, 70, 72, 72, 73];
pub(super) const CB_KEEP_ALIVE: [i32; 15] =
    [35, 36, 36, 38, 38, 39, 39, 38, 38, 38, 43, 43, 44, 44, 45];
pub(super) const CB_PING: [i32; 15] = [50, 51, 51, 53, 53, 55, 55, 54, 54, 54, 59, 59, 61, 61, 62];
pub(super) const CB_CHUNK_BATCH_FINISHED: [i32; 15] =
    [-1, 12, 12, 12, 12, 12, 12, 11, 11, 11, 11, 11, 11, 11, 11];
pub(super) const CB_UPDATE_HEALTH: [i32; 15] = [
    87, 89, 91, 93, 93, 98, 98, 97, 97, 97, 102, 102, 104, 104, 106,
];
pub(super) const CB_KICK_DISCONNECT: [i32; 15] =
    [26, 27, 27, 29, 29, 29, 29, 28, 28, 28, 32, 32, 32, 32, 32];
pub(super) const CB_PROFILELESS_CHAT: [i32; 15] =
    [27, 28, 28, 30, 30, 30, 30, 29, 29, 29, 33, 33, 33, 33, 33];
pub(super) const CB_PLAYER_CHAT: [i32; 15] =
    [53, 55, 55, 57, 57, 59, 59, 58, 58, 58, 63, 63, 65, 65, 66];
pub(super) const CB_SYSTEM_CHAT: [i32; 15] = [
    100, 103, 105, 108, 108, 115, 115, 114, 114, 114, 119, 119, 121, 121, 124,
];
pub(super) const CB_START_CONFIGURATION: [i32; 15] = [
    -1, 101, 103, 105, 105, 112, 112, 111, 111, 111, 116, 116, 118, 118, 120,
];
pub(super) const CB_COOKIE_REQUEST: [i32; 15] =
    [-1, -1, -1, 22, 22, 22, 22, 21, 21, 21, 21, 21, 21, 21, 21];
pub(super) const CB_ADD_RESOURCE_PACK: [i32; 15] =
    [64, 66, 68, 70, 70, 75, 75, 74, 74, 74, 79, 79, 81, 81, 82];
pub(super) const CB_TRANSFER: [i32; 15] = [
    -1, -1, -1, 115, 115, 122, 122, 122, 122, 122, 127, 127, 129, 129, 132,
];
pub(super) const SB_PLAYER_LOADED: [i32; 15] =
    [-1, -1, -1, -1, -1, -1, 42, 42, 43, 43, 43, 43, 44, 44, 44];
pub(super) const SB_KEEP_ALIVE: [i32; 15] =
    [18, 20, 21, 24, 24, 26, 26, 26, 27, 27, 27, 27, 28, 28, 28];
pub(super) const SB_PONG: [i32; 15] = [32, 35, 36, 39, 39, 41, 43, 43, 44, 44, 44, 44, 45, 45, 45];
pub(super) const SB_CHUNK_BATCH_RECEIVED: [i32; 15] =
    [-1, 7, 7, 8, 8, 9, 9, 9, 10, 10, 10, 10, 11, 11, 11];
pub(super) const SB_CLIENT_COMMAND: [i32; 15] =
    [7, 8, 8, 9, 9, 10, 10, 10, 11, 11, 11, 11, 12, 12, 12];
pub(super) const SB_CONFIGURATION_ACKNOWLEDGED: [i32; 15] =
    [-1, 11, 11, 12, 12, 14, 14, 14, 15, 15, 15, 15, 16, 16, 16];
pub(super) const SB_CHAT_MESSAGE: [i32; 15] = [5, 5, 5, 6, 6, 7, 7, 7, 8, 8, 8, 8, 9, 9, 9];
pub(super) const SB_CHAT_COMMAND: [i32; 15] = [4, 4, 4, 4, 4, 5, 5, 5, 6, 6, 6, 6, 7, 7, 7];
pub(super) const SB_COOKIE_RESPONSE: [i32; 15] =
    [-1, -1, -1, 17, 17, 19, 19, 19, 20, 20, 20, 20, 21, 21, 21];
pub(super) const SB_RESOURCE_PACK_RECEIVE: [i32; 15] =
    [36, 39, 40, 43, 43, 45, 47, 47, 48, 48, 48, 48, 49, 49, 50];
pub(super) const CFG_CB_SELECT_KNOWN_PACKS: [i32; 15] =
    [-1, -1, -1, 14, 14, 14, 14, 14, 14, 14, 14, 14, 14, 14, 15];
pub(super) const CFG_CB_CODE_OF_CONDUCT: [i32; 15] =
    [-1, -1, -1, -1, -1, -1, -1, -1, -1, -1, 19, 19, 19, 19, 20];
pub(super) const CFG_CB_ADD_RESOURCE_PACK: [i32; 15] =
    [-1, 6, 7, 9, 9, 9, 9, 9, 9, 9, 9, 9, 9, 9, 9];
pub(super) const CFG_CB_TRANSFER: [i32; 15] =
    [-1, -1, -1, 11, 11, 11, 11, 11, 11, 11, 11, 11, 11, 11, 12];

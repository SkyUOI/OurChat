import 'package:flutter/foundation.dart' show kIsWeb;
import 'dart:convert';
import 'package:drift/drift.dart' hide JsonKey;
import 'package:grpc/grpc.dart';
import 'package:ourchat/core/log.dart';
import 'package:ourchat/main.dart';
import 'package:ourchat/core/chore.dart';
import 'package:ourchat/core/database.dart' as db;
import 'package:ourchat/core/instance.dart';
import 'package:ourchat/service/ourchat/get_account_info/v1/get_account_info.pb.dart';
import 'package:ourchat/service/ourchat/v1/ourchat.pbgrpc.dart';
import 'package:fixnum/fixnum.dart';
import 'package:protobuf/well_known_types/google/protobuf/timestamp.pb.dart';
import 'package:riverpod_annotation/riverpod_annotation.dart';
import 'package:freezed_annotation/freezed_annotation.dart';

part 'account.freezed.dart';
part 'account.g.dart';

@freezed
abstract class AccountData with _$AccountData {
  factory AccountData({
    required Int64 id,
    required String username,
    required String ocid,
    String? avatarKey,
    String? displayName,
    String? status,
    String? email,
    @Default(false) bool emailVisible,
    // Session invitation privacy (issue #34): 0=everyone, 1=friends only,
    // 2=nobody. Null = not fetched yet. Public info, not persisted locally.
    int? sessionInvitationPolicy,
    required bool isMe,
    required OurChatTime publicUpdateTime,
    required OurChatTime updatedTime,
    required OurChatTime registerTime,
    required DateTime lastCheckTime,
    required List<Int64> friends,
    required List<Int64> sessions,
  }) = _AccountData;
}

@Riverpod(keepAlive: true)
class OurChatAccount extends _$OurChatAccount {
  @override
  AccountData build(String serverId, Int64 id) {
    // Initialize _stub (connection & token from this server's instance)
    _initStub();
    return AccountData(
      id: id,
      username: '',
      ocid: '',
      avatarKey: null,
      displayName: null,
      status: null,
      email: null,
      isMe: false,
      publicUpdateTime: OurChatTime.fromTimestamp(Timestamp()),
      updatedTime: OurChatTime.fromTimestamp(Timestamp()),
      registerTime: OurChatTime.fromTimestamp(Timestamp()),
      lastCheckTime: DateTime(0),
      friends: [],
      sessions: [],
    );
  }

  late OurChatServiceClient _stub;

  /// Server id this account provider is scoped to (from the family argument).
  /// Used to scope public table queries and to find the right connection.
  String get _serverId => serverId;
  db.OurChatDatabase? _privateDB;
  // Client-only fields, used only when isMe is true
  OurChatTime _latestMsgTime = OurChatTime.fromTimestamp(Timestamp());
  Future<bool>? _pendingFetch;

  void _initStub() {
    final inst =
        ref.read(instancesProvider)[AccountKey(_serverId, id)] ??
        instanceForServer(ref.container, _serverId);
    if (inst != null) {
      _stub = OurChatServiceClient(
        inst.server.channel,
        interceptors: inst.server.interceptor != null
            ? [inst.server.interceptor!]
            : [],
      );
      _privateDB = inst.privateDB;
    } else {
      // No instance for this server (e.g. not logged in yet): fall back to the global connection
      final srv = ref.read(ourChatServerProvider);
      _stub = OurChatServiceClient(
        srv.channel,
        interceptors: srv.interceptor != null ? [srv.interceptor!] : [],
      );
      _privateDB = privateDB;
    }
  }

  void recreateStub() {
    _initStub();
  }

  /// Whether [id] is on the friend list of the active account on this server.
  bool _isFriendOfActive(Int64 id) {
    final activeKey = ref.read(activeAccountProvider);
    if (activeKey == null || activeKey.serverId != _serverId) return false;
    return ref
        .read(ourChatAccountProvider(activeKey.serverId, activeKey.accountId))
        .friends
        .contains(id);
  }

  OurChatTime getLatestMsgTime() => _latestMsgTime;

  Future<bool> getAccountInfo({bool ignoreCache = false}) {
    return _pendingFetch ??= _loadAccount(ignoreCache).whenComplete(() {
      _pendingFetch = null;
    });
  }

  Future<bool> _loadAccount(bool ignoreCache) async {
    try {
      return await _fetchAccountInfo(
        state.id,
        ref.read(activeAccountProvider),
        ignoreCache,
      );
    } catch (error, stackTrace) {
      logger.w(
        'Could not load account data',
        error: error,
        stackTrace: stackTrace,
      );
      return false;
    }
  }

  Future<bool> _fetchAccountInfo(
    Int64 id,
    AccountKey? activeKey,
    bool ignoreCache,
  ) async {
    // Check cache freshness
    if (!ignoreCache &&
        DateTime.now().difference(state.lastCheckTime).inMinutes < 5) {
      logger.d("use account info cache");
      return true;
    }

    List<QueryValues> requestValues = [];
    db.OurChatDatabase pdb = _privateDB!;
    final isMe =
        ref.read(instancesProvider).containsKey(AccountKey(_serverId, id)) ||
        activeKey == AccountKey(_serverId, id);
    if (state.isMe != isMe) state = state.copyWith(isMe: isMe);
    bool publicDataNeedUpdate = false, privateDataNeedUpdate = false;
    var publicData =
        await (publicDB.select(publicDB.publicAccount)..where(
              (u) =>
                  u.serverId.equals(_serverId) &
                  u.id.equals(BigInt.parse(id.toString())),
            ))
            .getSingleOrNull();
    var privateData =
        await (pdb.select(pdb.account)
              ..where((u) => u.id.equals(BigInt.parse(id.toString()))))
            .getSingleOrNull();
    if (isMe &&
        privateData != null &&
        privateData.latestMsgTime.isAfter(_latestMsgTime.datetime)) {
      _latestMsgTime = OurChatTime.fromDatetime(privateData.latestMsgTime);
    }
    if (publicData == null) {
      publicDataNeedUpdate = true;
    } else {
      logger.d("get account public updated time");
      try {
        GetAccountInfoResponse res = await safeRequest(
          _stub.getAccountInfo,
          GetAccountInfoRequest(
            id: id,
            requestValues: [QueryValues.QUERY_VALUES_PUBLIC_UPDATED_TIME],
          ),
          getAccountInfoOnError,
          rethrowError: true,
        );
        if (OurChatTime.fromTimestamp(res.publicUpdatedTime) !=
            OurChatTime.fromDatetime(publicData.publicUpdateTime)) {
          publicDataNeedUpdate = true;
        }
      } catch (e) {
        return false;
      }
    }
    if (!publicDataNeedUpdate) {
      // Use local cache
      state = (state.copyWith(
        username: publicData!.username,
        ocid: publicData.ocid,
        avatarKey: publicData.avatarKey,
        status: publicData.status,
        publicUpdateTime: OurChatTime.fromDatetime(publicData.publicUpdateTime),
      ));
    }
    if (privateData == null ||
        (kIsWeb &&
            [privateData.friendsJson, privateData.sessionsJson].any(
              (value) => (jsonDecode(value) as List).any((id) => id is! String),
            ))) {
      if (isMe) {
        privateDataNeedUpdate = true;
      }
    } else {
      logger.d("get account private updated time");
      try {
        GetAccountInfoResponse res = await safeRequest(
          _stub.getAccountInfo,
          GetAccountInfoRequest(
            id: id,
            requestValues: [QueryValues.QUERY_VALUES_UPDATED_TIME],
          ),
          getAccountInfoOnError,
          rethrowError: true,
        );
        if (OurChatTime.fromTimestamp(res.updatedTime) !=
            OurChatTime.fromDatetime(privateData.updateTime)) {
          privateDataNeedUpdate = true;
        }
      } catch (e) {
        return false;
      }
    }
    logger.d(
      "accountId: $id,isMe: $isMe, private data need update: $privateDataNeedUpdate, public data need update: $publicDataNeedUpdate",
    );
    if (!privateDataNeedUpdate && isMe) {
      // Use local cache
      state = (state.copyWith(
        updatedTime: OurChatTime.fromDatetime(privateData!.updateTime),
        email: privateData.email,
        friends: [],
        sessions: [],
        registerTime: OurChatTime.fromDatetime(privateData.registerTime),
      ));
      // Parse friends and sessions
      List<Int64> friends = [];
      List<dynamic> friendsList = jsonDecode(privateData.friendsJson);
      for (int i = 0; i < friendsList.length; i++) {
        friends.add(Int64.parseInt(friendsList[i].toString()));
      }
      List<Int64> sessions = [];
      List<dynamic> sessionsList = jsonDecode(privateData.sessionsJson);
      for (int i = 0; i < sessionsList.length; i++) {
        sessions.add(Int64.parseInt(sessionsList[i].toString()));
      }
      state = (state.copyWith(friends: friends, sessions: sessions));
    }

    if (publicDataNeedUpdate) {
      requestValues.addAll([
        QueryValues.QUERY_VALUES_AVATAR_KEY,
        QueryValues.QUERY_VALUES_USER_NAME,
        QueryValues.QUERY_VALUES_PUBLIC_UPDATED_TIME,
        QueryValues.QUERY_VALUES_STATUS,
        QueryValues.QUERY_VALUES_OCID,
        QueryValues.QUERY_VALUES_EMAIL_VISIBLE,
        QueryValues.QUERY_VALUES_SESSION_INVITATION_POLICY,
      ]);
    }
    if (privateDataNeedUpdate) {
      requestValues.addAll([
        QueryValues.QUERY_VALUES_UPDATED_TIME,
        QueryValues.QUERY_VALUES_SESSIONS,
        QueryValues.QUERY_VALUES_FRIENDS,
        QueryValues.QUERY_VALUES_EMAIL,
        QueryValues.QUERY_VALUES_REGISTER_TIME,
      ]);
    }
    if (publicDataNeedUpdate ||
        privateDataNeedUpdate ||
        (isMe == false && _isFriendOfActive(id))) {
      logger.d("get account info");
      try {
        GetAccountInfoResponse res = await safeRequest(
          _stub.getAccountInfo,
          GetAccountInfoRequest(id: id, requestValues: requestValues),
          getAccountInfoOnError,
          rethrowError: true,
        );
        if (publicDataNeedUpdate) {
          await updatePublicData(res, publicData != null);
        }
        if (privateDataNeedUpdate) {
          await updatePrivateData(res, privateData != null);
        }
        if (_isFriendOfActive(id)) {
          // get displayname
          logger.d("get account display_name info");
          res = await safeRequest(
            _stub.getAccountInfo,
            GetAccountInfoRequest(
              id: id,
              requestValues: [QueryValues.QUERY_VALUES_DISPLAY_NAME],
            ),
            getAccountInfoOnError,
            rethrowError: true,
          );
          state = (state.copyWith(displayName: res.displayName));
        }
      } catch (e) {
        return false;
      }
    }
    state = (state.copyWith(lastCheckTime: DateTime.now()));
    logger.d("save account info to cache");
    return true;
  }

  Future updatePublicData(GetAccountInfoResponse res, bool isDataExist) async {
    logger.d("get account public info");
    state = (state.copyWith(
      avatarKey: res.avatarKey,
      username: res.userName,
      publicUpdateTime: OurChatTime.fromTimestamp(res.publicUpdatedTime),
      status: res.status,
      ocid: res.ocid,
      sessionInvitationPolicy: res.sessionInvitationPolicy,
    ));
    final id = state.id;
    final sid = _serverId;
    if (isDataExist) {
      // Update data
      (publicDB.update(publicDB.publicAccount)..where(
            (u) =>
                u.serverId.equals(sid) &
                u.id.equals(BigInt.parse(id.toString())),
          ))
          .write(
            db.PublicAccountCompanion(
              avatarKey: Value(res.avatarKey),
              username: Value(res.userName),
              publicUpdateTime: Value(
                OurChatTime.fromTimestamp(res.publicUpdatedTime).datetime,
              ),
              status: Value(res.status),
              ocid: Value(res.ocid),
            ),
          );
    } else {
      publicDB
          .into(publicDB.publicAccount)
          .insert(
            db.PublicAccountData(
              serverId: sid,
              id: BigInt.parse(id.toString()),
              avatarKey: res.avatarKey,
              username: res.userName,
              publicUpdateTime: OurChatTime.fromTimestamp(
                res.publicUpdatedTime,
              ).datetime,
              status: res.status,
              ocid: res.ocid,
            ),
          );
    }
  }

  Future updatePrivateData(GetAccountInfoResponse res, bool isDataExist) async {
    logger.d("update account private info");
    state = (state.copyWith(
      updatedTime: OurChatTime.fromTimestamp(res.updatedTime),
      email: res.email,
      friends: res.friends,
      sessions: res.sessions,
      registerTime: OurChatTime.fromTimestamp(res.registerTime),
    ));
    final id = state.id;
    final intFriendsId = res.friends.map((id) => id.toString()).toList();
    final intSessionsId = res.sessions.map((id) => id.toString()).toList();
    var localDb = _privateDB!;
    if (isDataExist) {
      await (localDb.update(
        localDb.account,
      )..where((u) => u.id.equals(BigInt.parse(id.toString())))).write(
        db.AccountCompanion(
          email: Value(res.email),
          registerTime: Value(
            OurChatTime.fromTimestamp(res.registerTime).datetime,
          ),
          updateTime: Value(
            OurChatTime.fromTimestamp(res.updatedTime).datetime,
          ),
          friendsJson: Value(jsonEncode(intFriendsId)),
          sessionsJson: Value(jsonEncode(intSessionsId)),
        ),
      );
    } else {
      await localDb
          .into(localDb.account)
          .insert(
            db.AccountData(
              id: BigInt.parse(id.toString()),
              email: res.email,
              registerTime: OurChatTime.fromTimestamp(
                res.registerTime,
              ).datetime,
              updateTime: OurChatTime.fromTimestamp(res.updatedTime).datetime,
              friendsJson: jsonEncode(intFriendsId),
              sessionsJson: jsonEncode(intSessionsId),
              latestMsgTime: _latestMsgTime.datetime,
            ),
          );
    }
  }

  Future<void> updateLatestMsgTime(OurChatTime time) async {
    if (!time.datetime.isAfter(_latestMsgTime.datetime)) return;
    final pdb = _privateDB!;
    final id = BigInt.parse(state.id.toString());
    await (pdb.update(pdb.account)..where(
          (u) =>
              u.id.equals(id) &
              u.latestMsgTime.isSmallerThanValue(time.datetime),
        ))
        .write(db.AccountCompanion(latestMsgTime: Value(time.datetime)));
    if (time.datetime.isAfter(_latestMsgTime.datetime)) {
      _latestMsgTime = time;
    }
  }

  String avatarUrl() {
    final base =
        instanceForServer(ref.container, _serverId)?.server.baseUrl() ??
        ref.read(ourChatServerProvider).baseUrl();
    return "$base/avatar?user_id=${state.id}&avatar_key=${state.avatarKey ?? ''}";
  }

  String getNameWithDisplayName() {
    final username = state.username;
    final displayName = state.displayName;
    if (displayName != null && displayName != "" && displayName != username) {
      return "$displayName ($username)";
    }
    return username;
  }

  String getDisplayNameOrName() {
    final displayName = state.displayName;
    final username = state.username;
    if (displayName != null && displayName != "") {
      return displayName;
    }
    return username;
  }

  void getAccountInfoOnError(GrpcError e) {
    showResultMessage(
      e.code,
      e.message,
      notFoundStatus: l10n.notFound(l10n.user),
      permissionDeniedStatus: l10n.permissionDenied("Get Account Info"),
      invalidArgumentStatus: l10n.internalError,
    );
  }
}

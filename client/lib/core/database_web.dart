import 'package:drift/drift.dart';
import 'package:drift/wasm.dart';
import 'package:fixnum/fixnum.dart';
import 'package:flutter/foundation.dart';
import 'package:web/web.dart' as web;

part 'database_web.g.dart';

DatabaseConnection _openWebDatabase(String name) {
  final baseUri = Uri.parse(web.document.baseURI);
  return DatabaseConnection.delayed(
    WasmDatabase.open(
      databaseName: name,
      sqlite3Uri: baseUri.resolve('sqlite3.wasm'),
      driftWorkerUri: baseUri.resolve(
        kReleaseMode ? 'drift_worker.min.js' : 'drift_worker.js',
      ),
    ).then((result) => DatabaseConnection(result.resolvedExecutor)),
  );
}

// ── Public (cross-account) schema ─────────────────────────────────────────
// Scoped by `serverId` so the same numeric id on different servers does not
// collide. See database_desktop.dart for the rationale.

class PublicSession extends Table {
  TextColumn get serverId => text()();
  Int64Column get sessionId => int64()();
  TextColumn get name => text()();
  TextColumn get avatarKey => text().nullable()();
  DateTimeColumn get createdTime => dateTime()();
  DateTimeColumn get updatedTime => dateTime()();
  IntColumn get size => integer()();
  TextColumn get description => text()();

  @override
  Set<Column> get primaryKey => {serverId, sessionId};
}

class PublicAccount extends Table {
  TextColumn get serverId => text()();
  Int64Column get id => int64()();
  TextColumn get username => text()();
  TextColumn get status => text().nullable()();
  TextColumn get avatarKey => text().nullable()();
  TextColumn get ocid => text()();
  DateTimeColumn get publicUpdateTime => dateTime()();

  @override
  Set<Column> get primaryKey => {serverId, id};
}

@DriftDatabase(tables: [PublicSession, PublicAccount])
class PublicOurChatDatabase extends _$PublicOurChatDatabase {
  PublicOurChatDatabase([QueryExecutor? executor])
    : super(executor ?? _openWebDatabase('publicOurChatDatabase'));

  @override
  int get schemaVersion => 2;

  @override
  MigrationStrategy get migration => MigrationStrategy(
    onCreate: (m) => m.createAll(),
    onUpgrade: (m, from, to) async {
      for (final t in allTables) {
        await m.deleteTable(t.actualTableName);
      }
      await m.createAll();
    },
  );
}

// ── Private (per account-on-a-server) schema ──────────────────────────────

class Account extends Table {
  Int64Column get id => int64()();
  TextColumn get email => text()();
  DateTimeColumn get registerTime => dateTime()();
  DateTimeColumn get updateTime => dateTime()();
  TextColumn get friendsJson => text()();
  TextColumn get sessionsJson => text()();

  DateTimeColumn get latestMsgTime => dateTime()();
}

class Session extends Table {
  Int64Column get sessionId => int64()();
  TextColumn get members => text()();
  TextColumn get roles => text()();
  TextColumn get myPermissions => text()();

  @override
  Set<Column> get primaryKey => {sessionId};
}

class Record extends Table {
  Int64Column get eventId => int64()();
  Int64Column get sessionId => int64().nullable()();
  IntColumn get eventType => integer()();
  Int64Column get sender => int64()();
  DateTimeColumn get time => dateTime()();
  TextColumn get data => text()();
  IntColumn get read => integer().withDefault(const Constant(0))();

  @override
  Set<Column> get primaryKey => {eventId};
}

@DriftDatabase(tables: [Account, Session, Record])
class OurChatDatabase extends _$OurChatDatabase {
  OurChatDatabase(String serverId, Int64 id, [QueryExecutor? executor])
    : super(executor ?? _openWebDatabase('OurChatDB_${serverId}_$id'));

  @override
  int get schemaVersion => 1;
}

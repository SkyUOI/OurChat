import 'dart:convert';

import 'package:flutter_riverpod/flutter_riverpod.dart'
    show ProviderListenableSelect;
import 'package:ourchat/core/config.dart';
import 'package:ourchat/core/instance.dart';
import 'package:riverpod_annotation/riverpod_annotation.dart';
import 'package:shared_preferences/shared_preferences.dart';

part 'recent_emoji.g.dart';

@Riverpod(keepAlive: true)
RecentEmojiStore recentEmojiStore(Ref ref) {
  final prefs = ref.watch(
    configProvider.select((config) => config.prefsWithCache),
  );
  return RecentEmojiStore(prefs);
}

class RecentEmojiStore {
  RecentEmojiStore(this._prefs);

  static const _limit = 24;
  final SharedPreferencesWithCache? _prefs;
  final _byAccount = <AccountKey, List<String>>{};
  Future<void> _pendingWrite = Future<void>.value();

  String _key(AccountKey account) =>
      'recentEmoji:${jsonEncode([account.serverId, account.accountId.toString()])}';

  List<String> forAccount(AccountKey account) =>
      _byAccount.putIfAbsent(account, () => _load(account));

  List<String> _load(AccountKey account) {
    try {
      final saved = _prefs?.getStringList(_key(account)) ?? const [];
      return List.unmodifiable(
        saved.where((emoji) => emoji.isNotEmpty).toSet().take(_limit),
      );
    } catch (_) {
      return const [];
    }
  }

  Future<void> record(AccountKey account, String emoji) {
    final updated = List<String>.unmodifiable(
      [
        emoji,
        ...forAccount(account).where((previous) => previous != emoji),
      ].take(_limit),
    );
    _byAccount[account] = updated;
    return _pendingWrite = _pendingWrite.then((_) async {
      try {
        await _prefs?.setStringList(_key(account), updated);
      } catch (_) {
        // The in-memory list remains available when persistence fails.
      }
    });
  }
}

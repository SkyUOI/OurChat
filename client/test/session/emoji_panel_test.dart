import 'package:fixnum/fixnum.dart';
import 'package:flutter/material.dart';
import 'package:flutter/services.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:mocktail/mocktail.dart';
import 'package:ourchat/core/instance.dart';
import 'package:ourchat/main.dart';
import 'package:ourchat/session/emoji_panel.dart';
import 'package:ourchat/session/recent_emoji.dart';
import 'package:shared_preferences/shared_preferences.dart';
import 'package:shared_preferences_platform_interface/in_memory_shared_preferences_async.dart';
import 'package:shared_preferences_platform_interface/shared_preferences_async_platform_interface.dart';
import 'package:ourchat/session/session_tab.dart';
import 'package:ourchat/session/state.dart';
import 'package:ourchat/service/ourchat/msg_delivery/v1/msg_delivery.pb.dart';
import 'test_harness.dart';

void main() {
  setUpAll(() {
    registerFallbackValue(SendMsgRequest());
  });

  testWidgets(
    'emoji button toggles the panel and tapping an emoji updates the draft',
    (tester) async {
      final client = MockOurChatClient();
      when(
        () => client.sendMsg(any(), options: any(named: 'options')),
      ).thenAnswer((_) => responseFutureOf(SendMsgResponse(msgId: Int64(100))));

      final container = ProviderContainer(
        overrides: [
          activeAccountTestOverride,
          ourChatServerProvider.overrideWithValue(FakeOurChatServer(client)),
          overrideAccount(Int64(1), buildTestAccount(Int64(1), 'alice')),
        ],
      );
      addTearDown(container.dispose);

      await tester.pumpWidget(
        buildTestApp(container: container, child: const SessionTab()),
      );
      container.read(sessionProvider.notifier).state = SessionState(
        tabIndex: TabType.session,
        currentSessionId: Int64(1),
        currentSessionRecords: const [],
      );
      await tester.pump();

      expect(find.byType(EmojiPanel), findsNothing);

      await tester.tap(find.byIcon(Icons.emoji_emotions));
      await tester.pumpAndSettle();
      expect(find.byType(EmojiPanel), findsOneWidget);

      final emojiFinder = find.descendant(
        of: find.byType(EmojiPanel),
        matching: find.text('😀'),
      );
      expect(emojiFinder, findsOneWidget);
      await tester.tap(emojiFinder);
      await tester.pump();

      expect(container.read(inputTextProvider), '😀');
      final field = tester.widget<TextFormField>(find.byType(TextFormField));
      expect(field.controller!.text, '😀');

      // Sending the message collapses the panel again.
      await tester.tap(find.text(l10n.send));
      await tester.pumpAndSettle();
      expect(find.byType(EmojiPanel), findsNothing);
      expect(container.read(inputTextProvider), '');
      final request =
          verify(
                () => client.sendMsg(
                  captureAny(),
                  options: any(named: 'options'),
                ),
              ).captured.single
              as SendMsgRequest;
      expect(request.markdownText, '😀');
    },
  );

  testWidgets('several emoji can be inserted in a row and categories switch', (
    tester,
  ) async {
    final container = ProviderContainer(
      overrides: [
        activeAccountTestOverride,
        ourChatServerProvider.overrideWithValue(
          FakeOurChatServer(MockOurChatClient()),
        ),
      ],
    );
    addTearDown(container.dispose);

    await tester.pumpWidget(
      buildTestApp(container: container, child: const SessionTab()),
    );
    container.read(sessionProvider.notifier).state = SessionState(
      tabIndex: TabType.session,
      currentSessionId: Int64(1),
      currentSessionRecords: const [],
    );
    await tester.pump();

    await tester.tap(find.byIcon(Icons.emoji_emotions));
    await tester.pumpAndSettle();

    // Two taps in a row keep the panel open and append both emoji.
    Future<void> tapEmoji(String emoji) async {
      await tester.tap(
        find.descendant(
          of: find.byType(EmojiPanel),
          matching: find.text(emoji),
        ),
      );
      await tester.pump();
    }

    await tapEmoji('😀');
    await tapEmoji('😃');
    expect(container.read(inputTextProvider), '😀😃');
    expect(find.byType(EmojiPanel), findsOneWidget);

    // Switch to the people category and pick from there.
    final peopleCategory = find.text(l10n.emojiCategoryPeople);
    await tester.ensureVisible(peopleCategory);
    await tester.pumpAndSettle();
    await tester.tap(peopleCategory);
    await tester.pumpAndSettle();
    await tapEmoji('👋');
    expect(container.read(inputTextProvider), '😀😃👋');
    await tester.pump(const Duration(seconds: 10));
  });

  testWidgets('search inserts at the caret and replaces a reversed selection', (
    tester,
  ) async {
    final client = MockOurChatClient();
    final container = ProviderContainer(
      overrides: [
        activeAccountTestOverride,
        ourChatServerProvider.overrideWithValue(FakeOurChatServer(client)),
      ],
    );
    addTearDown(container.dispose);
    await tester.pumpWidget(
      buildTestApp(container: container, child: const SessionTab()),
    );
    container.read(sessionProvider.notifier).state = SessionState(
      tabIndex: TabType.session,
      currentSessionId: Int64(1),
      currentSessionRecords: const [],
    );
    await tester.pump();
    final composer = find.byType(TextFormField);
    await tester.enterText(composer, 'Hi there');
    final controller = tester.widget<TextFormField>(composer).controller!;
    controller.selection = const TextSelection.collapsed(offset: 2);
    final toggle = find.byIcon(Icons.emoji_emotions);
    await tester.tap(toggle);
    await tester.pumpAndSettle();

    final search = find.descendant(
      of: find.byType(EmojiPanel),
      matching: find.byType(TextField),
    );
    await tester.enterText(search, 'GRINNING FACE');
    await tester.pumpAndSettle();
    await tester.tap(find.text('😀'));
    await tester.pump();
    expect(controller.text, 'Hi😀 there');
    expect(controller.selection, const TextSelection.collapsed(offset: 4));
    expect(container.read(inputTextProvider), 'Hi😀 there');
    expect(tester.widget<TextField>(search).controller!.text, 'GRINNING FACE');

    controller.selection = const TextSelection(baseOffset: 4, extentOffset: 2);
    await tester.enterText(search, '红心');
    await tester.pumpAndSettle();
    await tester.tap(find.text('❤️'));
    await tester.pump();
    expect(controller.text, 'Hi❤️ there');
    expect(controller.selection, const TextSelection.collapsed(offset: 4));

    await tester.enterText(search, '❤️');
    await tester.pumpAndSettle();
    expect(find.widgetWithText(InkWell, '❤️'), findsOneWidget);
    await tester.enterText(search, 'qzx-no-match');
    await tester.pumpAndSettle();
    expect(find.text(l10n.emojiNoResults), findsOneWidget);
    await tester.tap(find.byTooltip(l10n.emojiClearSearch));
    await tester.pumpAndSettle();
    expect(find.text(l10n.emojiCategorySmileys), findsOneWidget);

    final searchInput = tester.widget<TextField>(search);
    expect(searchInput.controller!.text, isEmpty);
    await tester.showKeyboard(search);
    await tester.sendKeyEvent(LogicalKeyboardKey.escape);
    await tester.pumpAndSettle();
    expect(find.byType(EmojiPanel), findsNothing);
    expect(
      tester
          .widget<IconButton>(
            find.ancestor(of: toggle, matching: find.byType(IconButton)),
          )
          .focusNode!
          .hasFocus,
      isTrue,
    );
    await tester.sendKeyEvent(LogicalKeyboardKey.enter);
    await tester.pumpAndSettle();
    expect(find.text(l10n.emojiRecent), findsOneWidget);
    expect(find.text('❤️'), findsOneWidget);
    expect(find.text('😀'), findsOneWidget);
    final editableSearch = find.descendant(
      of: search,
      matching: find.byType(EditableText),
    );
    final searchFocus = tester.widget<EditableText>(editableSearch).focusNode;
    for (var i = 0; i < 5 && !searchFocus.hasFocus; i++) {
      await tester.sendKeyEvent(LogicalKeyboardKey.tab);
      await tester.pumpAndSettle();
    }
    expect(searchFocus.hasFocus, isTrue);
    await tester.enterText(search, '😀');
    await tester.pumpAndSettle();
    // The clear button and the one matching emoji follow the search field.
    await tester.sendKeyEvent(LogicalKeyboardKey.tab);
    await tester.pumpAndSettle();
    await tester.sendKeyEvent(LogicalKeyboardKey.tab);
    await tester.pumpAndSettle();
    await tester.sendKeyEvent(LogicalKeyboardKey.space);
    await tester.pumpAndSettle();
    expect(controller.text, 'Hi❤️😀 there');

    container.read(sessionProvider.notifier).state = SessionState(
      tabIndex: TabType.session,
      currentSessionId: Int64(2),
      currentSessionRecords: const [],
    );
    await tester.pumpAndSettle();
    expect(find.byType(EmojiPanel), findsNothing);
  });

  testWidgets('fits a narrow chat with the soft keyboard visible', (
    tester,
  ) async {
    tester.view.devicePixelRatio = 1;
    tester.view.physicalSize = const Size(360, 640);
    addTearDown(tester.view.resetDevicePixelRatio);
    addTearDown(tester.view.resetPhysicalSize);
    addTearDown(tester.view.resetViewInsets);

    final container = ProviderContainer(
      overrides: [
        activeAccountTestOverride,
        ourChatServerProvider.overrideWithValue(
          FakeOurChatServer(MockOurChatClient()),
        ),
      ],
    );
    addTearDown(container.dispose);
    await tester.pumpWidget(
      buildTestApp(container: container, child: const SessionTab()),
    );
    container.read(sessionProvider.notifier).state = SessionState(
      tabIndex: TabType.session,
      currentSessionId: Int64(1),
      currentSessionRecords: const [],
    );
    await tester.pump();
    await tester.tap(find.byIcon(Icons.emoji_emotions));
    await tester.pumpAndSettle();
    final search = find.descendant(
      of: find.byType(EmojiPanel),
      matching: find.byType(TextField),
    );
    await tester.enterText(search, 'grinning face');
    await tester.pumpAndSettle();
    tester.view.viewInsets = const FakeViewPadding(bottom: 380);
    await tester.pumpAndSettle();

    expect(tester.takeException(), isNull);
    expect(tester.widget<TextField>(search).controller!.text, 'grinning face');
    final editable = find.descendant(
      of: search,
      matching: find.byType(EditableText),
    );
    expect(tester.widget<EditableText>(editable).focusNode.hasFocus, isTrue);
    expect(tester.getBottomRight(find.byType(TextFormField)).dy, lessThan(260));
    final firstResult = find.widgetWithText(InkWell, '😀');
    await tester.ensureVisible(firstResult);
    await tester.pumpAndSettle();
    await tester.tap(firstResult);
    await tester.pumpAndSettle();
    expect(container.read(inputTextProvider), '😀');
  });

  test(
    'recents cap, deduplicate and persist independently per account and server',
    () async {
      final previous = SharedPreferencesAsyncPlatform.instance;
      SharedPreferencesAsyncPlatform.instance =
          InMemorySharedPreferencesAsync.empty();
      addTearDown(() => SharedPreferencesAsyncPlatform.instance = previous);
      Future<SharedPreferencesWithCache> openPrefs() =>
          SharedPreferencesWithCache.create(
            cacheOptions: const SharedPreferencesWithCacheOptions(),
          );

      final store = RecentEmojiStore(await openPrefs());
      final first = AccountKey('one', Int64(1));
      final otherAccount = AccountKey('one', Int64(2));
      final otherServer = AccountKey('two', Int64(1));
      final emojis = emojiCategories.first.take(25).toList();
      await Future.wait(emojis.map((emoji) => store.record(first, emoji)));
      await store.record(first, emojis[1]);
      await store.record(otherAccount, '❤️');
      expect(store.forAccount(first), [
        emojis[1],
        ...emojis.skip(2).toList().reversed,
      ]);

      final reopened = RecentEmojiStore(await openPrefs());
      expect(reopened.forAccount(first), store.forAccount(first));
      expect(reopened.forAccount(otherAccount), ['❤️']);
      expect(reopened.forAccount(otherServer), isEmpty);

      final inMemory = RecentEmojiStore(null);
      await inMemory.record(first, '😀');
      expect(inMemory.forAccount(first), ['😀']);
    },
  );
}

import 'package:flutter/material.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:ourchat/auth.dart';
import 'package:ourchat/main.dart';
import 'package:ourchat/server_setting.dart';

import 'test_harness.dart';

/// The OurChat-style dark bottom snackbar used for auth errors.
final Color kAuthSnackBarColor = Colors.black87;

void main() {
  testWidgets('returning from server selection restores the login draft', (
    tester,
  ) async {
    final container = ProviderContainer();
    addTearDown(container.dispose);
    await tester.pumpWidget(
      buildTestApp(container: container, child: const Auth()),
    );

    const email = 'draft@test.local';
    await tester.enterText(find.byType(TextFormField).first, email);
    await tester.tap(find.text(l10n.selectServer));
    await tester.pumpAndSettle();
    expect(find.byType(ServerSetting), findsOneWidget);

    await tester.tap(find.byType(BackButton));
    await tester.pumpAndSettle();
    expect(find.byType(ServerSetting), findsNothing);
    expect(find.byType(Auth), findsOneWidget);
    expect(find.text(email), findsOneWidget);

    await tester.tap(find.text(l10n.selectServer));
    await tester.pumpAndSettle();
    await tester.binding.handlePopRoute();
    await tester.pumpAndSettle();
    expect(find.byType(Auth), findsOneWidget);
    expect(find.text(email), findsOneWidget);
  });

  testWidgets('login with empty fields is blocked without a snackbar', (
    tester,
  ) async {
    final container = ProviderContainer();
    addTearDown(container.dispose);

    await tester.pumpWidget(
      buildTestApp(container: container, child: const Login()),
    );

    await tester.tap(find.byIcon(Icons.login));
    await tester.pump();

    // Empty fields are blocked via inline form validation only — no snackbar.
    expect(find.byType(SnackBar), findsNothing);
    expect(find.text(l10n.cantBeEmpty), findsWidgets);
  });

  testWidgets('register with empty fields is blocked without a snackbar', (
    tester,
  ) async {
    final container = ProviderContainer();
    addTearDown(container.dispose);

    await tester.pumpWidget(
      buildTestApp(container: container, child: const Register()),
    );

    await tester.tap(find.byIcon(Icons.app_registration));
    await tester.pump();

    expect(find.byType(SnackBar), findsNothing);
    expect(find.text(l10n.cantBeEmpty), findsWidgets);
  });

  testWidgets('login failure surfaces the auth error in the dark snackbar', (
    tester,
  ) async {
    final container = ProviderContainer();
    addTearDown(container.dispose);

    await tester.pumpWidget(
      buildTestApp(container: container, child: const Login()),
    );

    final fields = find.byType(TextFormField);
    await tester.enterText(fields.at(0), 'user@test.local');
    await tester.enterText(fields.at(1), 'password123');
    await tester.tap(find.byIcon(Icons.login));
    await tester.pump();
    await tester.pump();

    // The default server has no uniqueIdentifier yet, so login fails with
    // l10n.serverNotIdentified — surfaced via the dark snackbar.
    final snackBar = tester.widget<SnackBar>(find.byType(SnackBar));
    expect(snackBar.backgroundColor, kAuthSnackBarColor);
    expect(find.text(l10n.serverNotIdentified), findsOneWidget);
  });
}

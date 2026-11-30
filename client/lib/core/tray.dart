import 'package:ourchat/core/log.dart';
import 'package:tray_manager/tray_manager.dart';

class DesktopTray {
  TrayIcon? _icon;

  void initialize(void Function() onShow) {
    try {
      final icon = TrayIcon.create();
      if (icon == null) return;
      _icon = icon;
      icon.addListener((event) {
        if (event is TrayIconClickedEvent) onShow();
      });
      setIcon(visible: true);
      icon.setTooltip('OurChat');
      icon.setVisible(true);
    } catch (error) {
      logger.w('Could not initialize the desktop tray: $error');
    }
  }

  void setIcon({required bool visible}) {
    final icon = _icon;
    if (icon == null) return;
    try {
      icon.icon = ImageAsset.fromAsset(
        visible
            ? 'assets/images/logo_without_text.png'
            : 'assets/images/empty.png',
      );
    } catch (error) {
      logger.w('Could not update the desktop tray: $error');
    }
  }

  void setMenu({
    required String showLabel,
    required String exitLabel,
    required void Function() onShow,
    required void Function() onExit,
  }) {
    final icon = _icon;
    if (icon == null) return;
    try {
      final menu = Menu.create();
      final show = MenuItem.createWithLabelAndType(
        showLabel,
        MenuItemType.normal,
      );
      final exit = MenuItem.createWithLabelAndType(
        exitLabel,
        MenuItemType.normal,
      );
      if (menu == null || show == null || exit == null) return;
      show.addListener((event) {
        if (event is MenuItemClickedEvent) onShow();
      });
      exit.addListener((event) {
        if (event is MenuItemClickedEvent) onExit();
      });
      menu.addItem(show);
      menu.addItem(exit);
      icon.setContextMenu(menu);
      icon.setContextMenuTrigger(ContextMenuTrigger.rightClicked);
    } catch (error) {
      logger.w('Could not set the desktop tray menu: $error');
    }
  }

  void dispose() {
    final icon = _icon;
    _icon = null;
    icon?.dispose();
  }
}

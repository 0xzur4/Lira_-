import QtQuick
import QtQuick.Controls
import QtQuick.Layouts

Window {
    id: dockWindow
    visible: false
    width: ipcClient.isLiveIso ? 604 : 472
    height: 82
    color: "transparent"
    title: "Lirai FloatingDock"

    readonly property var dockApps: [
        { appId: "files",   label: "Files",   glyph: "▤", hint: "Manajer Berkas" },
        { appId: "browser", label: "Browser", glyph: "◎", hint: "Peramban Web" },
        { appId: "apphub",  label: "App Hub", glyph: "❖", hint: "Universal App Hub (Flatpak/Proton/WinBoat/Waydroid)" },
        { appId: "seclab",  label: "SecLab",  glyph: "🛡", hint: "Lirai SecLab Scope & Firewall" },
        { appId: "studio",  label: "Studio",  glyph: "✦", hint: "Lirai Studio (Model, Kognisi, Undo)" }
    ]

    property int hoveredIndex: -1
    property bool installerHovered: false

    // Floating tooltip pill positioned above hovered dock item
    Rectangle {
        id: dockTooltip
        visible: dockWindow.hoveredIndex >= 0 || dockWindow.installerHovered
        z: 10
        anchors.top: parent.top
        anchors.horizontalCenter: parent.horizontalCenter
        implicitHeight: 24
        implicitWidth: tooltipText.implicitWidth + 18
        radius: 8
        color: theme.surfaceGlass
        border.width: 1
        border.color: dockWindow.installerHovered ? theme.success : theme.accent
        opacity: visible ? 1.0 : 0.0

        Behavior on opacity { NumberAnimation { duration: 110 } }
        Behavior on color { ColorAnimation { duration: theme.transitionMs } }
        Behavior on border.color { ColorAnimation { duration: theme.transitionMs } }

        Text {
            id: tooltipText
            anchors.centerIn: parent
            text: dockWindow.installerHovered
                ? "Install OS — Instal Lirai OS ke Disk (Calamares)"
                : (dockWindow.hoveredIndex >= 0
                    ? (dockWindow.dockApps[dockWindow.hoveredIndex].label + " — " + dockWindow.dockApps[dockWindow.hoveredIndex].hint)
                    : "")
            color: theme.textPrimary
            font.pixelSize: 11
            font.weight: Font.Medium
            Behavior on color { ColorAnimation { duration: theme.transitionMs } }
        }
    }

    // Floating glass pill container
    Rectangle {
        id: dockPill
        anchors.horizontalCenter: parent.horizontalCenter
        anchors.bottom: parent.bottom
        height: 52
        width: dockRow.implicitWidth + 28
        radius: Math.max(theme.cornerRadius, 14)
        color: theme.surfaceGlass
        border.width: 1
        border.color: theme.border

        Behavior on color { ColorAnimation { duration: theme.transitionMs; easing.type: Easing.OutCubic } }
        Behavior on border.color { ColorAnimation { duration: theme.transitionMs; easing.type: Easing.OutCubic } }

        RowLayout {
            id: dockRow
            anchors.centerIn: parent
            spacing: 10

            Repeater {
                model: dockWindow.dockApps

                delegate: Item {
                    id: dockSlot
                    required property var modelData
                    required property int index

                    implicitWidth: 76
                    implicitHeight: 40

                    readonly property bool isHovered: itemMouse.containsMouse
                    readonly property bool isSecLabActive: modelData.appId === "seclab" && ipcClient.securityProfile !== "daily"

                    Rectangle {
                        id: appTile
                        anchors.centerIn: parent
                        anchors.verticalCenterOffset: dockSlot.isHovered ? -5 : 0
                        width: 74
                        height: 36
                        radius: Math.min(theme.cornerRadius, 10)
                        scale: dockSlot.isHovered ? 1.12 : 1.0
                        color: dockSlot.isHovered
                            ? theme.accentSoft
                            : Qt.rgba(theme.surface.r, theme.surface.g, theme.surface.b, 0.35)
                        border.width: 1
                        border.color: dockSlot.isHovered
                            ? theme.accent
                            : (dockSlot.isSecLabActive ? theme.warning : theme.border)

                        Behavior on scale {
                            NumberAnimation { duration: 140; easing.type: Easing.OutBack }
                        }
                        Behavior on anchors.verticalCenterOffset {
                            NumberAnimation { duration: 140; easing.type: Easing.OutCubic }
                        }
                        Behavior on color {
                            ColorAnimation { duration: theme.transitionMs }
                        }
                        Behavior on border.color {
                            ColorAnimation { duration: theme.transitionMs }
                        }

                        RowLayout {
                            anchors.centerIn: parent
                            spacing: 5

                            Text {
                                text: dockSlot.modelData.glyph
                                color: dockSlot.isHovered ? theme.accent : theme.textPrimary
                                font.pixelSize: 13
                                Behavior on color { ColorAnimation { duration: theme.transitionMs } }
                            }

                            Text {
                                text: dockSlot.modelData.label
                                color: theme.textPrimary
                                font.pixelSize: 11
                                font.weight: dockSlot.isHovered ? Font.DemiBold : Font.Medium
                                Behavior on color { ColorAnimation { duration: theme.transitionMs } }
                            }
                        }

                        // Active indicator dot for SecLab or running AI Studio
                        Rectangle {
                            visible: dockSlot.isSecLabActive
                            width: 6
                            height: 6
                            radius: 3
                            anchors.horizontalCenter: parent.horizontalCenter
                            anchors.bottom: parent.bottom
                            anchors.bottomMargin: 2
                            color: ipcClient.securityProfile === "seclab_netaudit" ? theme.danger : theme.warning
                        }
                    }

                    MouseArea {
                        id: itemMouse
                        anchors.fill: parent
                        hoverEnabled: true
                        cursorShape: Qt.PointingHandCursor
                        onEntered: dockWindow.hoveredIndex = dockSlot.index
                        onExited: {
                            if (dockWindow.hoveredIndex === dockSlot.index) {
                                dockWindow.hoveredIndex = -1
                            }
                        }
                        onClicked: ipcClient.launchDockApp(dockSlot.modelData.appId)
                    }
                }
            }

            // Vertical divider + Live ISO Calamares Installer button (shown only on Live ISO)
            Rectangle {
                visible: ipcClient.isLiveIso
                width: 1
                height: 24
                color: theme.border
                opacity: 0.7
            }

            Item {
                id: installerSlot
                visible: ipcClient.isLiveIso
                implicitWidth: 96
                implicitHeight: 40

                Rectangle {
                    id: installerTile
                    anchors.centerIn: parent
                    anchors.verticalCenterOffset: dockWindow.installerHovered ? -5 : 0
                    width: 94
                    height: 36
                    radius: Math.min(theme.cornerRadius, 10)
                    scale: dockWindow.installerHovered ? 1.10 : 1.0
                    color: dockWindow.installerHovered
                        ? Qt.rgba(theme.success.r, theme.success.g, theme.success.b, 0.28)
                        : Qt.rgba(theme.success.r, theme.success.g, theme.success.b, 0.15)
                    border.width: 1
                    border.color: theme.success

                    Behavior on scale {
                        NumberAnimation { duration: 140; easing.type: Easing.OutBack }
                    }
                    Behavior on anchors.verticalCenterOffset {
                        NumberAnimation { duration: 140; easing.type: Easing.OutCubic }
                    }
                    Behavior on color {
                        ColorAnimation { duration: theme.transitionMs }
                    }

                    RowLayout {
                        anchors.centerIn: parent
                        spacing: 5

                        Text {
                            text: "⬇"
                            color: theme.success
                            font.pixelSize: 13
                            font.weight: Font.Bold
                        }

                        Text {
                            text: "Install OS"
                            color: theme.textPrimary
                            font.pixelSize: 11
                            font.weight: Font.DemiBold
                            Behavior on color { ColorAnimation { duration: theme.transitionMs } }
                        }
                    }
                }

                MouseArea {
                    anchors.fill: parent
                    hoverEnabled: true
                    cursorShape: Qt.PointingHandCursor
                    onEntered: dockWindow.installerHovered = true
                    onExited: dockWindow.installerHovered = false
                    onClicked: ipcClient.launchInstaller()
                }
            }
        }
    }
}

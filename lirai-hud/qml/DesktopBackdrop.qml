import QtQuick

Window {
    id: backdropWindow
    visible: false
    width: Screen.width
    height: Screen.height
    color: theme.surface
    title: "Lirai DesktopBackdrop"

    // Pure QtQuick gradient + soft layered circles (zero heavy shaders -> 60 FPS on VirtualBox llvmpipe)
    Rectangle {
        id: baseWallpaper
        anchors.fill: parent
        clip: true

        gradient: Gradient {
            GradientStop {
                position: 0.0
                color: Qt.darker(theme.surface, 1.48)
                Behavior on color { ColorAnimation { duration: theme.transitionMs; easing.type: Easing.OutCubic } }
            }
            GradientStop {
                position: 0.52
                color: theme.surface
                Behavior on color { ColorAnimation { duration: theme.transitionMs; easing.type: Easing.OutCubic } }
            }
            GradientStop {
                position: 1.0
                color: Qt.darker(theme.surface, 1.32)
                Behavior on color { ColorAnimation { duration: theme.transitionMs; easing.type: Easing.OutCubic } }
            }
        }

        // Top-left soft aurora glow (layered concentric translucent circles, shader-free)
        Rectangle {
            width: Math.min(parent.width, parent.height) * 0.92
            height: width
            radius: width / 2
            x: -width * 0.28
            y: -height * 0.34
            color: theme.accent
            opacity: 0.055

            Behavior on color { ColorAnimation { duration: theme.transitionMs; easing.type: Easing.OutCubic } }
        }

        Rectangle {
            width: Math.min(parent.width, parent.height) * 0.56
            height: width
            radius: width / 2
            x: -width * 0.16
            y: -height * 0.22
            color: theme.accent
            opacity: 0.075

            Behavior on color { ColorAnimation { duration: theme.transitionMs; easing.type: Easing.OutCubic } }
        }

        // Bottom-right soft aurora counterbalance glow
        Rectangle {
            width: Math.min(parent.width, parent.height) * 0.84
            height: width
            radius: width / 2
            anchors.right: parent.right
            anchors.bottom: parent.bottom
            anchors.rightMargin: -width * 0.26
            anchors.bottomMargin: -height * 0.30
            color: theme.accentSoft
            opacity: 0.14

            Behavior on color { ColorAnimation { duration: theme.transitionMs; easing.type: Easing.OutCubic } }
        }

        Rectangle {
            width: Math.min(parent.width, parent.height) * 0.44
            height: width
            radius: width / 2
            anchors.right: parent.right
            anchors.bottom: parent.bottom
            anchors.rightMargin: -width * 0.10
            anchors.bottomMargin: -height * 0.14
            color: theme.accent
            opacity: 0.05

            Behavior on color { ColorAnimation { duration: theme.transitionMs; easing.type: Easing.OutCubic } }
        }

        // Subtle geometric orbital accent rings in center background
        Rectangle {
            width: Math.min(parent.width, parent.height) * 0.62
            height: width
            radius: width / 2
            anchors.centerIn: parent
            color: "transparent"
            border.width: 1
            border.color: theme.border
            opacity: 0.16

            Behavior on border.color { ColorAnimation { duration: theme.transitionMs; easing.type: Easing.OutCubic } }
        }

        Rectangle {
            width: Math.min(parent.width, parent.height) * 0.38
            height: width
            radius: width / 2
            anchors.centerIn: parent
            color: "transparent"
            border.width: 1
            border.color: theme.accent
            opacity: 0.10

            Behavior on border.color { ColorAnimation { duration: theme.transitionMs; easing.type: Easing.OutCubic } }
        }

        // Subtle clean bottom-right corner watermark
        Column {
            anchors.right: parent.right
            anchors.bottom: parent.bottom
            anchors.rightMargin: 24
            anchors.bottomMargin: 20
            spacing: 2

            Text {
                anchors.right: parent.right
                text: "Lirai OS v2.1"
                color: theme.textPrimary
                opacity: 0.42
                font.pixelSize: 13
                font.weight: Font.DemiBold
                font.letterSpacing: 1.0
                font.family: "Inter, Noto Sans, sans-serif"

                Behavior on color { ColorAnimation { duration: theme.transitionMs } }
            }

            Text {
                anchors.right: parent.right
                text: ipcClient.isLiveIso
                    ? (theme.themeName + " • Live ISO")
                    : theme.themeName
                color: theme.textSecondary
                opacity: 0.34
                font.pixelSize: 10
                font.family: "JetBrains Mono, monospace"

                Behavior on color { ColorAnimation { duration: theme.transitionMs } }
            }
        }
    }
}

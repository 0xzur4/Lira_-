import QtQuick 2.15
import calamares.slideshow 1.0

Presentation {
    id: presentation

    Timer {
        interval: 8000
        running: presentation.activatedInCalamares
        repeat: true
        onTriggered: presentation.goToNextSlide()
    }

    Slide {
        Rectangle {
            anchors.fill: parent
            color: "#090D1A"

            Column {
                anchors.centerIn: parent
                spacing: 14
                width: parent.width * 0.8

                Text {
                    width: parent.width
                    horizontalAlignment: Text.AlignHCenter
                    text: "Lirai OS v2.1 — AI-Native Minimal Wayland"
                    color: "#F8FAFC"
                    font.pixelSize: 26
                    font.bold: true
                    wrapMode: Text.WordWrap
                }

                Text {
                    width: parent.width
                    horizontalAlignment: Text.AlignHCenter
                    text: "Arch Linux (linux-zen) + KDE KWin Minimal + Qt6 Layer-Shell HUD. Tanpa plasmashell, ultra-ringan (~380-450 MB RAM di Pure OS Mode)."
                    color: "#94A3B8"
                    font.pixelSize: 15
                    wrapMode: Text.WordWrap
                }
            }
        }
    }

    Slide {
        Rectangle {
            anchors.fill: parent
            color: "#090D1A"

            Column {
                anchors.centerIn: parent
                spacing: 14
                width: parent.width * 0.8

                Text {
                    width: parent.width
                    horizontalAlignment: Text.AlignHCenter
                    text: "5 Subvolume BTRFS + Anti-Ransomware Undo < 1 Detik"
                    color: "#38BDF8"
                    font.pixelSize: 24
                    font.bold: true
                    wrapMode: Text.WordWrap
                }

                Text {
                    width: parent.width
                    horizontalAlignment: Text.AlignHCenter
                    text: "@, @home, @lirai_state, @lirai_snapshots (Read-Only), dan @seclab dienkripsi opsional LUKS2 + AppArmor + nftables."
                    color: "#94A3B8"
                    font.pixelSize: 15
                    wrapMode: Text.WordWrap
                }
            }
        }
    }

    Slide {
        Rectangle {
            anchors.fill: parent
            color: "#090D1A"

            Column {
                anchors.centerIn: parent
                spacing: 14
                width: parent.width * 0.8

                Text {
                    width: parent.width
                    horizontalAlignment: Text.AlignHCenter
                    text: "Bebas Pilih Model AI — Atau Lanjut Tanpa AI (0 MB)"
                    color: "#A78BFA"
                    font.pixelSize: 24
                    font.bold: true
                    wrapMode: Text.WordWrap
                }

                Text {
                    width: parent.width
                    horizontalAlignment: Text.AlignHCenter
                    text: "Saat pertama masuk desktop, pilih Paket Otomatis, Cari/Import GGUF sendiri, atau Pure OS Mode (AI Off) kapan saja."
                    color: "#94A3B8"
                    font.pixelSize: 15
                    wrapMode: Text.WordWrap
                }
            }
        }
    }
}

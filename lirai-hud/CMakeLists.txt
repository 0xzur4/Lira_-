cmake_minimum_required(VERSION 3.22)

project(lirai-hud
    VERSION 2.1.0
    DESCRIPTION "Lirai OS v2.1 Always-On Qt6/QML Wayland LayerShellQt HUD"
    LANGUAGES CXX
)

set(CMAKE_CXX_STANDARD 20)
set(CMAKE_CXX_STANDARD_REQUIRED ON)
set(CMAKE_CXX_EXTENSIONS OFF)

if(CMAKE_INSTALL_PREFIX_INITIALIZED_TO_DEFAULT)
    set(CMAKE_INSTALL_PREFIX "/usr" CACHE PATH "Default install prefix for Arch Linux (/usr/bin/lirai-hud)" FORCE)
endif()

include(GNUInstallDirs)

find_package(Qt6 6.6 REQUIRED COMPONENTS
    Core
    Gui
    Qml
    Quick
    QuickControls2
    Network
    WaylandClient
)

find_package(LayerShellQt REQUIRED)
find_package(KF6WindowSystem REQUIRED)

qt_standard_project_setup(REQUIRES 6.6)

qt_add_executable(lirai-hud
    src/main.cpp
    src/ipc_client.h
    src/ipc_client.cpp
    src/theme_model.h
    src/theme_model.cpp
)

qt_add_qml_module(lirai-hud
    URI LiraiHud
    VERSION 2.1
    RESOURCE_PREFIX /
    QML_FILES
        qml/DesktopBackdrop.qml
        qml/TopStatusBar.qml
        qml/FloatingDock.qml
        qml/VoiceIntentBar.qml
        qml/LiveActionFeed.qml
        qml/PermissionDialog.qml
        qml/CursorAuraEffect.qml
)

target_compile_definitions(lirai-hud PRIVATE
    QT_DISABLE_DEPRECATED_UP_TO=0x060600
    LIRAI_HUD_VERSION="${PROJECT_VERSION}"
)

if(CMAKE_CXX_COMPILER_ID MATCHES "GNU|Clang")
    target_compile_options(lirai-hud PRIVATE
        -Wall
        -Wextra
        -Wpedantic
    )
endif()

target_link_libraries(lirai-hud PRIVATE
    Qt6::Core
    Qt6::Gui
    Qt6::Qml
    Qt6::Quick
    Qt6::QuickControls2
    Qt6::Network
    Qt6::WaylandClient
    LayerShellQt::Interface
    KF6::WindowSystem
)

# Installs binary to /usr/bin/lirai-hud (respecting CMAKE_INSTALL_PREFIX=/usr & DESTDIR)
install(TARGETS lirai-hud
    RUNTIME DESTINATION ${CMAKE_INSTALL_BINDIR}
)

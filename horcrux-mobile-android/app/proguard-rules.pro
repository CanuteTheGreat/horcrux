# Release build (R8). The Rust client core is reached through uniffi's
# generated Kotlin bindings, which call it through JNA: JNA looks up
# Structure fields, Callback methods and its own native glue by name, so
# all of them must survive shrinking and renaming.
-keep class com.sun.jna.** { *; }
-keepclassmembers class * extends com.sun.jna.** { public *; }
-keep class * implements com.sun.jna.** { *; }
-dontwarn java.awt.**
-dontwarn com.sun.jna.**

# uniffi bindings of horcrux-console-ffi (structures, callback interfaces,
# the ConsoleListener vtable the Rust side calls back through)
-keep class uniffi.horcrux_console_ffi.** { *; }
-keepclassmembers class uniffi.horcrux_console_ffi.** { *; }

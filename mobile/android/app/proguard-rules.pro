# Keep UniFFI generated bindings and JNA native mappings
-keep class uniffi.waku_mobile_core.** { *; }
-keep class com.sun.jna.** { *; }
-keepclassmembers class * extends com.sun.jna.** { public *; }
-dontwarn java.awt.*
-dontwarn javax.swing.*

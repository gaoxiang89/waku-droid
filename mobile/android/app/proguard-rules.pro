# Keep UniFFI generated bindings, JNA native mappings, and Termux JNI bridge
-keepattributes Signature,InnerClasses,EnclosingMethod
-keep class uniffi.waku_mobile_core.** { *; }
-keep class com.sun.jna.** { *; }
-keepclassmembers class * extends com.sun.jna.** { public *; }
-keep class com.termux.terminal.JNI { *; }
-dontwarn java.awt.*
-dontwarn javax.swing.*

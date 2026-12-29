# What AGP's proguard-android-optimize.txt keeps that Compose's own rules don't. Everything else
# is R8's to rename, merge and drop, as in a release build that ships.
-allowaccessmodification
-keepattributes AnnotationDefault,EnclosingMethod,InnerClasses,RuntimeVisibleAnnotations,Signature,SourceFile,LineNumberTable

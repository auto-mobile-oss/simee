// simee's in-device keychain tool (#2518): lists the keychain items of the access groups it is
// built with, and deletes the ones named. securityd serves a program the items of the groups its
// keychain-access-groups entitlement names and no others, so simee builds the tool once per app,
// with that app's own groups linked into __TEXT,__entitlements, where the simulator reads a
// program's entitlements. No item's secret is ever asked for: attributes come without it.
//
// Usage: keychaintool list | keychaintool delete <ref>...
//
// `list` prints one JSON array, an object per item: its attributes under Security's own names,
// "class" (genp, inet, cert, keys) and "ref", the item's persistent reference in base64, which
// names that one item to `delete`. Data attributes are {"base64": ...}, dates seconds since 1970.
// `delete` prints an array with each reference's OSStatus. Anything that fails altogether prints
// "error: <OSStatus> <what>" and exits 1.
#import <Foundation/Foundation.h>
#import <Security/Security.h>

static int print_json(id value) {
    NSError *error = nil;
    NSData *json = [NSJSONSerialization dataWithJSONObject:value options:NSJSONWritingSortedKeys error:&error];
    if (json == nil) {
        printf("error: 0 %s\n", error.localizedDescription.UTF8String);
        return 1;
    }
    fwrite(json.bytes, 1, json.length, stdout);
    printf("\n");
    return 0;
}

static id plain(id value) {
    if ([value isKindOfClass:[NSString class]] || [value isKindOfClass:[NSNumber class]]) {
        return value;
    }
    if ([value isKindOfClass:[NSDate class]]) {
        return @([(NSDate *)value timeIntervalSince1970]);
    }
    if ([value isKindOfClass:[NSData class]]) {
        return @{@"base64" : [(NSData *)value base64EncodedStringWithOptions:0]};
    }
    return nil;
}

static int list(void) {
    NSArray *classes = @[ (__bridge id)kSecClassGenericPassword, (__bridge id)kSecClassInternetPassword,
                          (__bridge id)kSecClassCertificate, (__bridge id)kSecClassKey ];
    NSMutableArray *items = [NSMutableArray array];
    for (id class in classes) {
        NSDictionary *query = @{
            (__bridge id)kSecClass : class,
            (__bridge id)kSecMatchLimit : (__bridge id)kSecMatchLimitAll,
            (__bridge id)kSecAttrSynchronizable : (__bridge id)kSecAttrSynchronizableAny,
            (__bridge id)kSecReturnAttributes : @YES,
            (__bridge id)kSecReturnPersistentRef : @YES,
        };
        CFTypeRef found = NULL;
        OSStatus status = SecItemCopyMatching((__bridge CFDictionaryRef)query, &found);
        if (status == errSecItemNotFound) {
            continue;
        }
        if (status != errSecSuccess) {
            printf("error: %d SecItemCopyMatching(%s)\n", (int)status, [class UTF8String]);
            return 1;
        }
        for (NSDictionary *attributes in (__bridge_transfer NSArray *)found) {
            NSMutableDictionary *item = [NSMutableDictionary dictionary];
            for (NSString *key in attributes) {
                id value = [key isEqual:(__bridge id)kSecValuePersistentRef] ? nil : plain(attributes[key]);
                if (value != nil) {
                    item[key] = value;
                }
            }
            NSData *ref = attributes[(__bridge id)kSecValuePersistentRef];
            item[@"ref"] = [ref base64EncodedStringWithOptions:0] ?: @"";
            item[@"class"] = class;
            [items addObject:item];
        }
    }
    return print_json(items);
}

static int delete_items(NSArray<NSString *> *refs) {
    NSMutableArray *answers = [NSMutableArray array];
    for (NSString *ref in refs) {
        NSData *data = [[NSData alloc] initWithBase64EncodedString:ref options:0];
        OSStatus status = errSecParam;
        if (data != nil) {
            status = SecItemDelete((__bridge CFDictionaryRef) @{(__bridge id)kSecValuePersistentRef : data});
        }
        [answers addObject:@((int)status)];
    }
    return print_json(answers);
}

int main(void) {
    @autoreleasepool {
        NSArray<NSString *> *args = NSProcessInfo.processInfo.arguments;
        NSString *verb = args.count > 1 ? args[1] : @"";
        if ([verb isEqual:@"list"] && args.count == 2) {
            return list();
        }
        if ([verb isEqual:@"delete"] && args.count > 2) {
            return delete_items([args subarrayWithRange:NSMakeRange(2, args.count - 2)]);
        }
        printf("error: 0 usage: keychaintool list | delete <ref>...\n");
        return 1;
    }
}
